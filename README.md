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
>
> **本ソフトウェアは無保証です。データ消失を含め、使用によって生じたいかなる損害についても
> 作者は責任を負いません。すべて自己責任でご利用ください。**

## 入手

[Releases](../../releases) の zip に `partmove.exe` と `ssdclone.exe` が入っています (静的 CRT、
追加ランタイム不要)。**管理者として開いたターミナル**から実行します。

ソースからビルドする場合 (Rust 1.85 以降、MSVC ツールチェーン):

```
cargo build --release
```

どちらのツールも `--apply` を付けない限り計画を表示するだけで、ディスクには書き込みません。

`--apply` を付けると、書き込みの直前に書き込み先ディスクの型番・シリアル番号・容量・バス種別・
既存パーティションを表示し、**シリアル番号の末尾 4 桁** (シリアルを報告しないディスクでは容量の
数字) の入力を求めます。一致しなければ何も書かずに終了します。ディスク番号は抜き差しで変わるため、
この確認で番号の打ち間違いを防ぎます。`--yes` を付けるとこの確認を省略できます (テストスクリプト
用)。stdin が対話コンソールでない環境では、`--yes` なしの `--apply` は拒否されます。

`--apply` で実行した内容 (日時・コマンドライン・元/宛先ディスクの情報・計画・確認方法・結果) は
実行ログに残ります。`--log <ファイル>` で指定、既定は
`%ProgramData%\disk-manage\logs\<ツール名>.log` です。

# partmove

Windows 標準機能はボリュームを「後ろから縮小」「直後の空きへ拡張」しかできない。
`C | 回復 | D` の並びで C を広げたいとき:

1. `diskpart` で D を後ろ側から縮小
2. `partmove` で D → 回復 の順に右へスライド
3. `diskpart` で C を `extend`

```
partmove list <disk#>
partmove move <disk#> <partition#> (--to <offset> | --by <+/-size>) [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>]
partmove resume [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>]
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
ssdclone clone <src disk#> <dst disk#> [--apply] [--no-vss] [--no-verify] [--yes] [--log <file>]
```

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
| NTFS は VSS スナップショットから、使用中クラスタだけ読む | 稼働中でも一時点で整合した (電源断直後と同等の) 状態をコピー。空き領域は読まない |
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

- VSS はライター無し (`ClientAccessible`) なので、コピーされる状態は「その瞬間に電源を切った」
  のと同じ (NTFS ジャーナルで整合、アプリのデータは各アプリのクラッシュ耐性次第)。重いアプリは閉じておく
- 同じディスク GUID のため、両方つないだままだと Windows は宛先をオフラインにする (正常)。
  入れ替え後に元ディスクを外付けでつなぐ場合も同様
- ボリュームごとに別のスナップショットなので、ボリューム間は数秒ずれた時点になる
- 複製先の初回マウント時、各 NTFS ボリュームで volsnap のイベント 29 (「検出時にシャドウ コピーが中止されました」)
  が 1 回ずつ記録される。ゼロ埋めした VSS ストアを volsnap が破棄した記録で、以後は出ず、VSS は普通に使える

# 検証

| 層 | 内容 | 実行 |
|---|---|---|
| モデル検査 | `spec/PartMove.tla` (partmove のアルゴリズム) を TLC で全状態探索。任意時点のクラッシュ、チャンク内セクタの任意順・部分書き込みを含む。不変条件 JournalSound / SourceIntact / MountableIsWhole / Done と終了性 | `java -cp tla2tools.jar tlc2.TLC -config spec/Right.cfg spec/PartMove.tla` (他に Left / Big / BigLeft / RightSmallChunk) |
| 反例確認 | チャンク > 距離 (`BugChunkTooBig.cfg`)、タイプ変更なし (`BugNoHide.cfg`) で TLC が違反を検出することを確認 | 同上 |
| ステートフル PBT | `tests/pbt.rs`: インメモリディスクに操作数ベースのクラッシュ注入 (破れた書き込み、GPT/ジャーナルは原子的に反映 or 未反映)。crash/resume/偽ジャーナル/再計画のランダム列の各ステップで TLA+ と同じ不変条件、最後に完走 (liveness) | `cargo test --release` |
| PBT | `tests/clone_pbt.rs`: GPT の生成→書き込み→両コピーの解析が元と一致、ヘッダ/エントリ 1 バイト破損の検出、小さすぎる宛先の拒否、ビットマップ→ラン変換が立っているビットを過不足なく覆う、NTFS ブートセクタ解析 (spc 全 256 値)、`copy_extents` が範囲外を書かない・書き込み化けを verify で検出、読むたびに変わるクラスタ (VSS ストアのモデル) を除外すれば verify が通り、除外しなければ失敗する | `cargo test --release` |
| ユニット+PBT | `tests/confirm.rs`: 確認トークン (シリアル末尾 4 桁、シリアル無しなら容量) の導出と照合、非対話 stdin や不一致での拒否、`--yes`/`--log` の解析、ストレージデスクリプタと識別情報の表示、実行ログのレコードと時刻 | `cargo test --release` |
| ミューテーション | gpt/clone: 202 個中 caught 186、無限ループによる timeout 12、ビルド不能 4、**見逃し 0** | `cargo mutants --file src/gpt.rs --file src/clone.rs`、partmove 側は `--file src/engine.rs --file src/guid.rs` |
| VHDX (partmove) | `tests/vhdx-test.ps1`: 4 GB VHDX に `C | 回復 | D` を再現 → 縮小 → スライド → 拡張 → ハッシュ照合 + chkdsk。`-CrashTest` で途中 kill → resume | 管理者 pwsh で `pwsh -File tests\vhdx-test.ps1 [-CrashTest] [-Dir <作業フォルダ>]` (既定 `X:\disk-manage-testenv`。システムディスク以外に置く) |
| VHDX (ssdclone) | `tests/clone-vhdx-test.ps1`: partmove のテスト VHDX (マウント中、VSS 経由) を 5 GB の空 VHDX へ複製 → 元を外して複製をオンライン → 全ファイルのハッシュ照合 + chkdsk | 管理者 pwsh で `pwsh -File tests\clone-vhdx-test.ps1 [-Dir <作業フォルダ>]` (vhdx-test と同じフォルダ) |
| VMware 起動 | `tests/vmware/boot-test.ps1`: ホストで Windows 11 を DISM 展開した 40 GB ディスク (ESP, MSR, C, 回復, Data) を VMware で起動。ゲスト自身が稼働中のシステムディスクを 48 GB の空ディスクへ `ssdclone` → 電源断 → 元ディスクを外して複製だけで起動 → ゲスト内でディスク GUID・パーティション配置・ファイルハッシュ (複製直前に書いた 64 MiB 含む)・`Repair-Volume -Scan`・WinRE・シャドウコピーが持ち込まれていないこと・複製上で VSS スナップショットが作れることを確認 | 管理者 pwsh で `pwsh -File tests\vmware\boot-test.ps1`。ssdclone を直した後は Windows を作り直さず `pwsh -Command "& tests\vmware\boot-test.ps1 -Stage payload,clone,boot"` |

`src/win.rs` (Win32 呼び出し) は VHDX / VMware テストでのみ検証している。

VMware テストの結果 (2026-10-24, Windows 11 Enterprise 評価版 26300, VMware 15.5.7): PASS。複製 14.9 GiB を 17 分 (HDD 上の仮想ディスク同士、
読み戻し照合込み)、複製のみで起動 → ハッシュ 8 件一致・C/Data とも NoErrorsFound・WinRE 有効・ディスク GUID と
全パーティションの位置/GUID 一致・新規スナップショット作成 OK。予期しないシャットダウン記録 (41/6008) が残るのは
クラッシュ整合の複製として想定どおり。初回の実行では Data ボリュームの verify が VSS ストアの領域で失敗し、
VSS ストア等の除外を入れるきっかけになった。

VMware テストの前提: VMware Workstation 15.5 以降 (Hyper-V 有効のホストでは WHP 経由で動く)、
Windows 11 評価版 ISO (`-Iso`)、`-Dir` (既定 `X:\Virtual Machines\ssdclone-test`) に約 60 GB。
Windows 11 の TPM/セキュアブート要件は DISM 展開なので問われない。

# 構成

```
src/
  lib.rs, engine.rs, guid.rs   partmove の中核 (Win32 非依存。インメモリディスクでテスト)
  gpt.rs, clone.rs             GPT の解析/生成、NTFS ビットマップ→範囲、範囲コピー + verify
  confirm.rs, runlog.rs        --apply 前の宛先確認プロンプトと実行ログ
  win.rs                       Win32 (ディスク/ボリューム IOCTL、VSS、特権)
  main.rs                      partmove CLI
  bin/ssdclone.rs              ssdclone CLI
spec/                          TLA+ 仕様と TLC 設定
tests/                         PBT (Rust) と VHDX / VMware の結合テスト (PowerShell)
```

# ライセンス

次のいずれかを選んで利用できます。

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) または <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT License ([LICENSE-MIT](LICENSE-MIT) または <https://opensource.org/licenses/MIT>)

明示的に別段の表明をしない限り、あなたが本プロジェクトへの取り込みを意図して提出したコントリビューションは、
Apache-2.0 ライセンスの定義に従い、追加の条項や条件なしに上記のデュアルライセンスで提供されるものとします。
