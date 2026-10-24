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
ssdclone clone <src disk#> <dst disk#> [--apply] [--no-vss] [--no-verify] [--decrypt]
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
パーティションがある (生コピーでは稼働中の不整合な状態になるため。手順は下の「BitLocker /
デバイスの暗号化」)。

注意:

- VSS はライター無し (`ClientAccessible`) なので、コピーされる状態は「その瞬間に電源を切った」
  のと同じ (NTFS ジャーナルで整合、アプリのデータは各アプリのクラッシュ耐性次第)。重いアプリは閉じておく
- 同じディスク GUID のため、両方つないだままだと Windows は宛先をオフラインにする (正常)。
  入れ替え後に元ディスクを外付けでつなぐ場合も同様
- ボリュームごとに別のスナップショットなので、ボリューム間は数秒ずれた時点になる
- 複製先の初回マウント時、各 NTFS ボリュームで volsnap のイベント 29 (「検出時にシャドウ コピーが中止されました」)
  が 1 回ずつ記録される。ゼロ埋めした VSS ストアを volsnap が破棄した記録で、以後は出ず、VSS は普通に使える

## BitLocker / デバイスの暗号化

Windows 11 の新しい PC では「デバイスの暗号化」(BitLocker) が最初から有効なことが多い。暗号化された
パーティション (ブートセクタが `-FVE-FS-`) があると、ssdclone は dry run の時点で拒否し、該当する
ボリュームを挙げて次の手順を表示する:

1. `manage-bde -status` で各ボリュームの状態を確認する
2. 回復キーを控える: `manage-bde -protectors -get C:`。このディスク以外の場所に保存する
   (Microsoft アカウントでデバイスの暗号化を有効にした場合は https://aka.ms/myrecoverykey にもある)
3. `manage-bde -off C:` (設定 > デバイスの暗号化 > オフ でも同じ) で解除し、`manage-bde -status` の
   変換状態が「暗号化は完全に解除されています」(Fully Decrypted) になるまで待つ。バックグラウンドで進み、
   PC はその間も使える
4. `ssdclone clone 0 N --apply`
5. 新しいディスクで起動したら `manage-bde -on C: -RecoveryPassword` (または設定でオン) で暗号化し直し、
   新しい回復キーを控える。元のディスクは復号されたままなので、再利用・廃棄の前に消去か再暗号化する

### `--decrypt`: 復号せずに複製する (実験的)

ロック解除済みの BitLocker ボリュームは、ボリュームデバイスとその VSS スナップショット越しには
平文の NTFS として読める (ディスク上は暗号文)。`--decrypt` を付けると ssdclone はその平文ビューから
使用中クラスタだけをコピーし、**宛先には暗号化されていない通常の NTFS** を作る:

```
manage-bde -unlock D: -RecoveryPassword <回復キー>   # ロックされていればまず解除
ssdclone clone 0 N --decrypt --apply
```

- 実行前に各ボリュームの変換状態を `Win32_EncryptableVolume` で確認し、**ロック中・暗号化中・
  復号中のボリュームがひとつでもあれば拒否**する。対象は「完全に暗号化済み + ロック解除済み」だけ
- `--no-vss` とは併用できない (スナップショット越しにしか平文が読めないため)
- "used space only" 暗号化もそのまま扱える (平文ビューは変換状態に関係なく NTFS 全体を見せる)
- 平文ビューは最後の NTFS クラスタまでしか届かない。その先の FVE メタデータ領域は宛先では
  ゼロ埋めし (平文の宛先には要らない)、ボリューム末尾のバックアップブートセクタは
  ブートセクタの複製として書き直す
- 宛先は起動すれば暗号化なしの普通のディスク。**新しいディスクは誰でも読める状態になる**ので、
  起動後すぐ BitLocker を掛け直し、それまでは物理的な保管に注意すること。実行前後に警告を表示する
- ドライブレターのないボリュームは `manage-bde -unlock \\?\Volume{...}\ -RecoveryPassword ...` の
  ようにボリューム GUID パスで解除できる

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
| VMware 起動 | `tests/vmware/boot-test.ps1`: ホストで Windows 11 を DISM 展開した 40 GB ディスク (ESP, MSR, C, 回復, Data) を VMware で起動。ゲスト自身が稼働中のシステムディスクを 48 GB の空ディスクへ `ssdclone` → 電源断 → 元ディスクを外して複製だけで起動 → ゲスト内でディスク GUID・パーティション配置・ファイルハッシュ (複製直前に書いた 64 MiB 含む)・`Repair-Volume -Scan`・WinRE・シャドウコピーが持ち込まれていないこと・複製上で VSS スナップショットが作れることを確認 | 管理者 pwsh で `pwsh -File tests\vmware\boot-test.ps1`。ssdclone を直した後は Windows を作り直さず `pwsh -Command "& tests\vmware\boot-test.ps1 -Stage payload,clone,boot"` |

`src/win.rs` (Win32 呼び出し) は VHDX / VMware テストでのみ検証している。

VMware テストの結果 (2026-10-24, Windows 11 Enterprise 評価版 26300, VMware 15.5.7): PASS。複製 14.9 GiB を 17 分 (HDD 上の仮想ディスク同士、
読み戻し照合込み)、複製のみで起動 → ハッシュ 8 件一致・C/Data とも NoErrorsFound・WinRE 有効・ディスク GUID と
全パーティションの位置/GUID 一致・新規スナップショット作成 OK。予期しないシャットダウン記録 (41/6008) が残るのは
クラッシュ整合の複製として想定どおり。初回の実行では Data ボリュームの verify が VSS ストアの領域で失敗し、
VSS ストア等の除外を入れるきっかけになった。

`--decrypt` の結果 (同日、VMware、`-BitLocker data` と `-BitLocker os`): PASS。
`-BitLocker data` は Data ボリュームを、`-BitLocker os` は Data + OS ボリュームを used-space-only で
暗号化 (Data は回復パスワード、C: は TPM がないのでパスワード保護 + ポリシー変更、XtsAes256)
したまま複製 → 複製のみで起動 → ハッシュ 8 件一致・C/Data とも NoErrorsFound・両ボリュームとも
解除なしでそのままマウントされ FullyDecrypted・複製上で BitLocker の再有効化も成功。
元ボリュームの末尾 (FVE メタデータ領域) はゼロ埋め、バックアップブートセクタは所定の位置に
書き戻される。暗号化した OS ボリュームの複製・読み戻し照合は BitLocker の復号が効くぶん遅い
(この環境では約 40 分)。

VMware テストの前提: VMware Workstation 15.5 以降 (Hyper-V 有効のホストでは WHP 経由で動く)、
Windows 11 評価版 ISO (`-Iso`)、`-Dir` (既定 `X:\Virtual Machines\ssdclone-test`) に約 60 GB。
Windows 11 の TPM/セキュアブート要件は DISM 展開なので問われない。

# 構成

```
src/
  lib.rs, engine.rs, guid.rs   partmove の中核 (Win32 非依存。インメモリディスクでテスト)
  gpt.rs, clone.rs             GPT の解析/生成、NTFS ビットマップ→範囲、範囲コピー + verify
  bitlocker.rs                 BitLocker ボリュームの判定、拒否時に表示する手順
  win.rs                       Win32 (ディスク/ボリューム IOCTL、VSS、特権)
  main.rs                      partmove CLI
  bin/ssdclone.rs              ssdclone CLI
spec/                          TLA+ 仕様と TLC 設定
tests/                         PBT (Rust) と VHDX / VMware の結合テスト (PowerShell)
```
