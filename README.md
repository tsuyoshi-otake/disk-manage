# disk-manage

Windows 用のディスク操作 CLI 2 本 (Rust)。

| ツール | できること |
|---|---|
| `partmove` | GPT パーティションをデータごと同じディスク上の別の位置へスライドする。`C | 回復 | D` の並びで D を縮めて C を広げる、など Windows 標準機能ではできない配置換え用 |
| `ssdclone` | 起動中の Windows のシステムディスクを、そのまま別の SSD へ複製する (SSD 移行用) |

> [!WARNING]
> **実験段階です (v0.1.x)。** 正しさはモデル検査・プロパティベーステスト・ミューテーションテスト・
> VHDX・VMware で検証していますが、**物理ディスクでの実績はまだありません**。
> 使う前に必ずバックアップを取ってください。既知の制限は [Issues](../../issues) にあります。

## 入手

[Releases](../../releases) の zip に `partmove.exe` と `ssdclone.exe` が入っています (静的 CRT、
追加ランタイム不要)。**管理者として開いたターミナル**から実行します。

ソースからビルドする場合 (Rust 1.85 以降、MSVC ツールチェーン):

```
cargo build --release
```

どちらのツールも `--apply` を付けない限り計画を表示するだけで、ディスクには書き込みません。

# partmove

Windows 標準機能はボリュームを「後ろから縮小」「直後の空きへ拡張」しかできない。
`C | 回復 | D` の並びで C を広げたいとき:

1. `diskpart` で D を後ろ側から縮小
2. `partmove` で D → 回復 の順に右へスライド
3. `diskpart` で C を `extend`

```
partmove list <disk#>
partmove move <disk#> <partition#> (--to <offset> | --by <+/-size>) [--journal <file>] [--apply] [--allow-system-disk]
partmove resume [--journal <file>] [--apply] [--allow-system-disk]
```

- サイズはバイト数か K/M/G/T 付き (2 進)。`--by 600M` など
- Windows の入ったディスクは `--allow-system-disk` なしでは拒否
- ジャーナルは**移動対象と別のディスク**に置くこと (例 `--journal X:\partmove.journal`)
- 途中で止まったら同じ `--journal` で `resume --apply`
- 移動するボリュームはロックできる (開いているファイルがない) 必要がある。C: 自体は動かせない

## 安全設計

| 仕組み | 理由 |
|---|---|
| コピー前に GPT タイプを専用 GUID (`MOVING`) に変更 | クラッシュ→再起動しても Windows が半端な位置の FS をマウント・修復しない |
| ボリュームを lock + dismount し、完了まで保持 | 移動中の書き込み・再マウントを防ぐ |
| チャンク ≤ 移動距離 | 書きかけのチャンクを再コピーしても未コピーの元データを壊さない (冪等) |
| チャンクごとにジャーナルを fsync + atomic rename | どこで落ちても再開できる |
| 再開時に GUID / 位置 / 長さ / タイプをジャーナルと照合 | 別ディスク・別状態のジャーナルで盲目的にコピーしない |
| 開始位置とタイプは 1 回の `IOCTL_DISK_SET_DRIVE_LAYOUT_EX` で同時に戻す | 中間状態が存在しない |

# ssdclone

```
ssdclone clone <src disk#> <dst disk#> [--apply] [--no-vss] [--no-verify] [--strict-writers]
```

- `--strict-writers`: VSS ライターが 1 つでも失敗したら中止する (既定は警告して続行。下の「注意」参照)

手順:

1. 新 SSD を USB ケースか空きスロットで接続し、`diskpart` → `select disk N` → `clean`
2. `ssdclone clone 0 N` で計画表示 (dry run) → `ssdclone clone 0 N --apply`
3. シャットダウンして SSD を入れ替え、起動
4. 増えた容量は末尾に未割り当てとして残る。D を `extend`、または `partmove` で
   回復/D を後ろへスライドしてから C を `extend`

## 安全設計

| 仕組み | 理由 |
|---|---|
| ディスク GUID・パーティション GUID・位置・属性をそのまま複製 | BCD / MountedDevices / NVRAM のブートエントリがそのまま有効。入れ替えるだけで起動する |
| 元ディスクは読み取り専用で開く | 失敗・中断しても元は無傷。再実行すればよい |
| NTFS は VSS スナップショットから、使用中クラスタだけ読む。複製するすべての NTFS ボリュームを 1 つのスナップショットセットに入れ、VSS ライターを関与させる (`IVssBackupComponents`: GatherWriterMetadata → PrepareForBackup → DoSnapshotSet → ライターの状態を確認) | 稼働中でも全ボリュームが同じ一時点の状態になる。ライターを持つアプリ (レジストリ、WMI、SQL Server など) はスナップショットの直前にデータを書き出して凍結するので、アプリ整合になる。空き領域は読まない |
| スナップショットは非永続・自動解放 (`VSS_CTX_BACKUP`)。コピーが済んだら BackupComplete、それ以外の終わり方では AbortBackup | スナップショットはコピー中だけ存在し、ssdclone が強制終了されても VSS が削除する (デッドクライアントの検出に数分かかることがある) |
| 自動回復 (auto-recovery) を無効にする (`VSS_VOLSNAP_ATTR_NO_AUTORECOVERY`) | 自動回復ありだと、レジストリの `FilesNotToSnapshot` に載ったファイル (`%windir%\SoftwareDistribution`、Outlook の `.ost` など) がスナップショットから削除され、複製から抜け落ちる |
| バックアップの種類はコピー (`VSS_BT_COPY`)、コンポーネントモードなし | ボリューム全体を複製するので全ライターが対象。コピーバックアップなので、BackupComplete を通知してもライターのバックアップ履歴やログの切り詰めは変わらない (普段のバックアップ運用を乱さない) |
| スナップショットが凍結しないファイルはコピーしない: VSS ストア (`System Volume Information\*{3808876b-c176-4e48-b7ae-04046e6cc752}`)、`pagefile.sys`、`swapfile.sys`、`hiberfil.sys`。VSS ストアと hiberfil は宛先でゼロ埋め | VSS は自分のストアを copy-on-write しないので、スナップショット経由で読んでも中身がコピー中に変わる (VMware テストで verify 失敗として発見)。ゼロ埋めで古いシャドウコピーや古い休止イメージが複製先に残らない |
| ESP / MSR など NTFS 以外はディスクから生コピー | |
| 先に宛先の GPT を消し、データ → GPT (バックアップ → プライマリ → 保護 MBR) の順に書く | 途中で止まった宛先は「有効なディスク」に見えない |
| GPT は宛先の容量に合わせて作り直し (バックアップヘッダは宛先末尾) | 大きい SSD へも小さい SSD へも (最後のパーティションが収まれば) 移せる |
| コピーした範囲をすべて読み戻して比較 (`--no-verify` で省略) | 宛先の書き込み不良を検出 |

拒否する条件: 宛先 = 元、宛先が起動中 Windows のディスク、宛先にボリュームがある、
論理セクタサイズが違う、最後のパーティションが宛先に収まらない、BitLocker で暗号化された
パーティションがある (先に `manage-bde -off` で解除する。VSS から使用中クラスタだけを読む方式は
暗号化ボリュームに使えず、生コピーでは稼働中の不整合な状態になるため)。

注意:

- VSS ライターを持つアプリはアプリ整合の状態で複製される。ライターのないアプリのデータは
  「その瞬間に電源を切った」のと同じ (NTFS ジャーナルで整合、アプリのデータは各アプリのクラッシュ耐性次第)。
  重いアプリは閉じておく
- VSS ライターが失敗したとき (失敗したライター名・状態・エラーコードを表示する) は、既定では警告して続行する。
  ファイルシステムの整合性はライターと関係なく保たれ、そのライターのデータがクラッシュ整合 (従来の方式・電源断と同じ)
  になるだけなので。中止すると、残る手段が `--no-vss` (稼働中のボリュームをそのまま読む不整合なコピー) になってしまう。
  `--strict-writers` を付けると中止する (スナップショットは破棄)。原因は `vssadmin list writers` で調べ、
  直してから再実行するとよい
- 自動回復を無効にしているので、スナップショット取得後に自分のデータを修復するライター (Hyper-V、Exchange など) や
  TxF (トランザクション NTFS) の未完了トランザクションは、修復前のクラッシュ整合の状態で複製される
- 同じディスク GUID のため、両方つないだままだと Windows は宛先をオフラインにする (正常)。
  入れ替え後に元ディスクを外付けでつなぐ場合も同様
- 複製先の初回マウント時、NTFS ボリュームで volsnap のイベント 29 (「検出時にシャドウ コピーが中止されました」)
  が記録されることがある。ゼロ埋めした VSS ストアを volsnap が破棄した記録で、以後は出ず、VSS は普通に使える

# 検証

| 層 | 内容 | 実行 |
|---|---|---|
| モデル検査 | `spec/PartMove.tla` (partmove のアルゴリズム) を TLC で全状態探索。任意時点のクラッシュ、チャンク内セクタの任意順・部分書き込みを含む。不変条件 JournalSound / SourceIntact / MountableIsWhole / Done と終了性 | `java -cp tla2tools.jar tlc2.TLC -config spec/Right.cfg spec/PartMove.tla` (他に Left / Big / BigLeft / RightSmallChunk) |
| 反例確認 | チャンク > 距離 (`BugChunkTooBig.cfg`)、タイプ変更なし (`BugNoHide.cfg`) で TLC が違反を検出することを確認 | 同上 |
| ステートフル PBT | `tests/pbt.rs`: インメモリディスクに操作数ベースのクラッシュ注入 (破れた書き込み、GPT/ジャーナルは原子的に反映 or 未反映)。crash/resume/偽ジャーナル/再計画のランダム列の各ステップで TLA+ と同じ不変条件、最後に完走 (liveness) | `cargo test --release` |
| PBT | `tests/clone_pbt.rs`: GPT の生成→書き込み→両コピーの解析が元と一致、ヘッダ/エントリ 1 バイト破損の検出、小さすぎる宛先の拒否、ビットマップ→ラン変換が立っているビットを過不足なく覆う、NTFS ブートセクタ解析 (spc 全 256 値)、`copy_extents` が範囲外を書かない・書き込み化けを verify で検出、読むたびに変わるクラスタ (VSS ストアのモデル) を除外すれば verify が通り、除外しなければ失敗する | `cargo test --release` |
| ミューテーション | gpt/clone: 202 個中 caught 186、無限ループによる timeout 12、ビルド不能 4、**見逃し 0** | `cargo mutants --file src/gpt.rs --file src/clone.rs`、partmove 側は `--file src/engine.rs --file src/guid.rs` |
| VHDX (partmove) | `tests/vhdx-test.ps1`: 4 GB VHDX に `C | 回復 | D` を再現 → 縮小 → スライド → 拡張 → ハッシュ照合 + chkdsk。`-CrashTest` で途中 kill → resume | 管理者 pwsh で `pwsh -File tests\vhdx-test.ps1 [-CrashTest] [-Dir <作業フォルダ>]` (既定 `X:\disk-manage-testenv`。システムディスク以外に置く) |
| VHDX (ssdclone) | `tests/clone-vhdx-test.ps1`: partmove のテスト VHDX (マウント中、VSS 経由) を 5 GB の空 VHDX へ複製 → 元を外して複製をオンライン → 全ファイルのハッシュ照合 + chkdsk | 管理者 pwsh で `pwsh -File tests\clone-vhdx-test.ps1 [-Dir <作業フォルダ>]` (vhdx-test と同じフォルダ) |
| VMware 起動 | `tests/vmware/boot-test.ps1`: ホストで Windows 11 を DISM 展開した 40 GB ディスク (ESP, MSR, C, 回復, Data) を VMware で起動。ゲスト自身が稼働中のシステムディスクを 48 GB の空ディスクへ `ssdclone` → 電源断 → 元ディスクを外して複製だけで起動 → ゲスト内でディスク GUID・パーティション配置・ファイルハッシュ (複製直前に書いた 64 MiB と、`FilesNotToSnapshot` に登録したファイルを含む)・`Repair-Volume -Scan`・WinRE・シャドウコピーが持ち込まれていないこと・複製上で VSS スナップショットが作れることを確認。複製の直後には `vssadmin list writers` で全ライターが Stable / No error であることを確認 | 管理者 pwsh で `pwsh -File tests\vmware\boot-test.ps1`。ssdclone を直した後は Windows を作り直さず `pwsh -Command "& tests\vmware\boot-test.ps1 -Stage payload,clone,boot"` |
| VSS (ホスト) | `examples/vss_probe.rs`: 指定したボリュームを 1 つのスナップショットセットに入れ、ライターの状態を表示し、スナップショットデバイスからビットマップとブートセクタを読む (ライブのボリュームと比較)。`--file` でそのファイルがスナップショットにあるか、`--autorecovery` で自動回復ありの場合と比べられる。`--hold` 中に強制終了すれば、VSS がスナップショットを消すことを確認できる | 管理者で `cargo run --release --example vss_probe -- X: [<ボリューム>...] [--autorecovery] [--file <パス>] [--hold <秒>]` |

`src/win.rs` と `src/vss.rs` (Win32 / COM 呼び出し) は VHDX / VMware / ホストの VSS テストでのみ検証している。

VMware テストの結果 (2026-10-25, Windows 11 Enterprise 評価版 26300, VMware 15.5.7): PASS。複製 15 GiB を 17 分 (HDD 上の仮想ディスク同士、
読み戻し照合込み)。複製には 3 つの NTFS ボリュームが 1 つのスナップショットセットに入り、10 のライターは全て Stable / No error で完遂。
複製のみで起動 → ハッシュ 9 件一致 (複製直前に書いた 64 MiB と、`FilesNotToSnapshot` に登録したファイルを含む)・C/Data とも
NoErrorsFound・WinRE 有効・ディスク GUID と全パーティションの位置/GUID 一致・複製上で新規スナップショット作成 OK。
予期しないシャットダウン記録 (41/6008) が残るのはクラッシュ整合の複製として想定どおり。初回の実行では Data ボリュームの
verify が VSS ストアの領域で失敗し、VSS ストア等の除外を入れるきっかけになった。

ホスト側では `examples/vss_probe.rs` で確認済み: X: (実 HDD) 単独と、VHDX の 2 ボリュームを 1 つのセットに入れた場合のどちらでも
ライターは全員 no error。スナップショットデバイスから NTFS ビットマップとブートセクタを読め、スナップショット取得後の書き込みは
スナップショット側に見えない (時点の凍結を確認)。プロセスを強制終了した場合でも、VSS が数分後にスナップショットを削除する。
なお実ボリュームと VHDX 上のボリューム (入れ子のボリューム) を 1 つのセットに混在させることは Windows 側が
`VSS_E_NESTED_VOLUME_LIMIT` で拒否する。ssdclone は同一ディスクのボリュームだけをセットに入れるので、この制限には当たらない。

VMware テストの前提: VMware Workstation 15.5 以降 (Hyper-V 有効のホストでは WHP 経由で動く)、
Windows 11 評価版 ISO (`-Iso`)、`-Dir` (既定 `X:\Virtual Machines\ssdclone-test`) に約 60 GB。
Windows 11 の TPM/セキュアブート要件は DISM 展開なので問われない。

# 構成

```
src/
  lib.rs, engine.rs, guid.rs   partmove の中核 (Win32 非依存。インメモリディスクでテスト)
  gpt.rs, clone.rs             GPT の解析/生成、NTFS ビットマップ→範囲、範囲コピー + verify
  win.rs                       Win32 (ディスク/ボリューム IOCTL、特権)
  vss.rs                       VSS リクエスター (IVssBackupComponents: スナップショットセット、ライター)
  main.rs                      partmove CLI
  bin/ssdclone.rs              ssdclone CLI
examples/vss_probe.rs          VSS リクエスターのホスト確認用
spec/                          TLA+ 仕様と TLC 設定
tests/                         PBT (Rust) と VHDX / VMware の結合テスト (PowerShell)
```
