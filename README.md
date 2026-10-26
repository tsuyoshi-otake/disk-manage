# disk-manage

Windows 用のディスク操作 CLI 2 本と、それを包む GUI (Rust)。

| ツール | できること |
|---|---|
| `partmove` | GPT パーティションをデータごと同じディスク上の別の位置へスライドする。`C | 回復 | D` の並びで D を縮めて C を広げる、など Windows 標準機能ではできない配置換え用 |
| `ssdclone` | 起動中の Windows のシステムディスクを、そのまま別の SSD へ複製する (SSD 移行用) |
| `disk-manage-gui` | 上の 2 本を `--json` で呼ぶ GUI。ディスク一覧・OS の移行・パーティションの移動・「C: を広げる」・中断した作業の再開を、画面ごとの説明つきウィザードで行う |

> [!WARNING]
> **実験段階です (v0.x)。** 正しさはモデル検査・プロパティベーステスト・ミューテーションテスト・
> VHDX・VMware で検証していますが、**物理ディスクでの実績はまだありません**。
> 使う前に必ずバックアップを取ってください。既知の制限は [Issues](../../issues) にあります。
>
> **本ソフトウェアは無保証です。データ消失を含め、使用によって生じたいかなる損害についても
> 作者は責任を負いません。すべて自己責任でご利用ください。**

## 入手

[Releases](../../releases) に 2 つの形があります。

- **インストーラー `disk-manage-vX.Y.Z-setup.exe`** (おすすめ): `C:\Program Files\disk-manage` に 3 つの exe を
  入れ、スタートメニュー (任意でデスクトップ) にショートカットを作ります。アンインストールは「設定 → アプリ」から。
  - インストール先は Program Files 内に限られます。GUI は管理者権限で動き、同じフォルダの `partmove.exe` /
    `ssdclone.exe` を実行するため、標準ユーザーが書き換えられる場所には置けないようにしています。
  - partmove / ssdclone の実行中は、インストール (更新) もアンインストールも拒否します。
  - 実行ログ (`%ProgramData%\disk-manage\logs`) とジャーナルはアンインストールしても残ります。
  - コード署名がまだないため、初回は SmartScreen の警告が出ます ([#8](../../issues/8))。ダウンロードしたら
    `SHA256SUMS.txt` と照合してください。
- **zip `disk-manage-vX.Y.Z-windows-x64.zip`** (ポータブル): 展開した 3 つを同じフォルダに置いたまま使います。

どちらも静的 CRT で、追加のランタイムはいりません (WebView2 ランタイムは Windows 10/11 に標準で入っています)。
GUI は `disk-manage-gui.exe` を起動します (管理者権限を要求します)。CLI は**管理者として開いたターミナル**から実行します。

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
- ベーシック GPT ディスクのみ。MBR・ダイナミックディスク・Storage Spaces は拒否
  ([対応環境](#対応環境))
- Windows の入ったディスクは `--allow-system-disk` なしでは拒否
- ジャーナルは**移動対象と別のディスク**に置くこと (例 `--journal X:\partmove.journal`)
- 途中で止まったら同じ `--journal` で `resume --apply`
- 移動するボリュームはロックできる (開いているファイルがない) 必要がある。C: 自体は動かせない

## allocate (D: → C: へ容量を移す)

上記 3 工程 (縮小・スライド・拡張) を 1 コマンドにまとめる。C: を使いながら起動したまま
D: の空きを C: へ回せる:

```
partmove allocate <disk#> --from <part#> --to <part#> --size <n> [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>] [--json]
```

- `--from` が `--to` より後ろにあることが前提。`C | 回復 | D` なら `--from D --to C` で、
  間に挟まった回復・MSR などの NTFS でないパーティションは自動で右へスライドされる
- 手順は (必要なら WinRE 無効化) → `--from` を縮小 → 間のパーティションと `--from` を右へ
  移動 → `--to` を拡張 → (無効化したら WinRE 再有効化)。1 本のジャーナルで全部まとめて管理し、
  どの途中で落ちても同じ `--journal` の `resume --apply` で続きから再開する。
  再開時はまず全ステップのパーティション GUID を現在のディスクと照合してから動くので、
  壊れた/別のディスクのジャーナルは何も実行せず拒否される
- ドナーのパーティション GUID は変えずに移動するので、ドナーに別の Windows が入っている
  デュアルブート構成でも BCD の指す先は変わらない (BCD は GUID でパーティションを特定する)
- 実行前チェック: ベーシック GPT、NTFS、BitLocker なし、ドナーの縮小可能量
  (`Get-PartitionSupportedSize`)、ページファイル/休止/スワップファイルがドナーに載っていない
  こと、ターゲットがシステムボリュームでも良いが移動対象ではないことなど。NG なら理由を
  出して何も触らずに拒否する
- ページファイルが D: にある場合は先に C: へ移して再起動する。GUI は止まった理由と対処を
  表示し、「ページファイルを移す」→「今すぐ再起動」のボタンでそのまま実行できる。C: には今の
  ページファイルと同じくらいの容量 (+ 余裕 2 GiB) が要り、足りなければボタンを出さず変更も
  拒否する。再起動は 1 分後で、それまでは「再起動を取り消す」で止められる。コマンドでは:

  ```
  partmove pagefile                          # 使用中・設定中のページファイルを表示
  partmove pagefile --off D: [--apply]       # D: の設定を外す (残らなければ C: にシステム管理サイズで作る)
  ```

  変更するのはレジストリの PagingFiles (仮想メモリ設定) だけで、ディスクには書き込まない。
  `--apply` は確認 (`yes` 入力か `--yes`) が必要で、実行ログに残る。反映は再起動後
  (再起動前は事前チェックが「再起動待ち」として止める)
- `--json` で計画・各ステップ・進捗を機械可読で出力する (GUI が使う。[docs/json-protocol.md](docs/json-protocol.md))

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
ssdclone clone <src disk#> <dst disk#> [--apply] [--no-vss] [--no-verify] [--strict-writers] [--grow-c] [--decrypt] [--yes] [--log <file>]
```

- `--strict-writers`: VSS ライターが 1 つでも失敗したら中止する (既定は警告して続行。下の「注意」参照)

手順:

1. 新 SSD を USB ケースか空きスロットで接続し、`diskpart` → `select disk N` → `clean`
2. `ssdclone clone 0 N` で計画表示 (dry run) → `ssdclone clone 0 N --apply`。
   大きい SSD へ移して C を広げたいときは、どちらにも `--grow-c` を付ける ([下記](#--grow-c))
3. シャットダウンして SSD を入れ替え、起動
4. 増えた容量を使う:
   - `--grow-c` 付きで複製した場合、増えた容量は C の直後に未割り当てとして空いている。
     管理者 PowerShell で C を広げる (diskpart なら `select volume C` → `extend`):
     ```
     Resize-Partition -DriveLetter C -Size (Get-PartitionSupportedSize -DriveLetter C).SizeMax
     ```
   - 付けずに複製した場合、増えた容量は末尾に未割り当てとして残る。D を `extend`、または
     `partmove` で回復/D を後ろへスライドしてから C を `extend`

## --grow-c

宛先が元より大きいとき、C (起動中の Windows のパーティション) より後ろにあるパーティション
(回復、D など) を、増えた容量ぶん (1 MiB 単位に切り捨て) まとめて後ろへずらして書く。

- 後ろのパーティションは順序・サイズ・互いの間隔・パーティション GUID・属性をそのまま保ち、
  移動量が 1 MiB の倍数なので 1 MiB アライメントも保つ。ディスク末尾からの距離は元と同じになる
- C とそれより前 (ESP、MSR) は元と同じ位置。増えた容量がそのまま C の直後に空く
- コピーと読み戻し照合は通常の複製と同じで、書き込み先の位置だけが変わる。ディスク GUID も同じ
- 宛先が元と同じ容量なら何も動かない。元より小さい宛先でも動かさない (通常の複製と同じく、
  最後のパーティションが収まらなければ拒否。詰めて小さい SSD へ移す方向は未対応)
- 移動した NTFS ボリュームは、ブートセクタ (と末尾のバックアップ) の hidden sectors
  (パーティション開始 LBA) を新しい位置に書き換える。`format` が書く値と同じにするため
- 回復パーティションが移動しても WinRE は有効なまま。BCD 側はパーティションを GUID で
  特定するので変わらず、ReAgent.xml の記録位置 (offset) も初回起動時に新しい位置へ
  自動更新される (VMware テストで確認)
- 元ディスクが起動中の Windows のディスクのときだけ使える (C をそこから特定する)

C 自体は ssdclone では広げず、入れ替えて起動した後に Windows 標準の拡張 (`Resize-Partition`
/ diskpart `extend`) で広げる。起動中のボリュームをパーティション表と NTFS ごと拡張する処理は
Windows 自身のものが最も確実で、同じことを自前で実装しても得るものがない。複製時にオフラインで
NTFS のメタデータ ($Bitmap、ブートセクタ等) を書き換える方式は、誤ればシステムボリュームを壊し、
しかも読み戻し照合では検出できないので採らない。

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
元がベーシック GPT 以外のディスク (MBR・ダイナミック・Storage Spaces。宛先側のダイナミック・
Storage Spaces も拒否。MBR の宛先は消去して使えるため可)、元と宛先の論理セクタサイズが違う、
最後のパーティションが宛先に収まらない、BitLocker で暗号化された
パーティションがある (`--decrypt` なしの場合。生コピーでは稼働中の不整合な状態になるため。手順は下の
「BitLocker / デバイスの暗号化」)、`--grow-c` で元ディスクが起動中の Windows のディスクでない。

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

# 対応環境

| 環境 | 状態 |
|---|---|
| Windows 11, ベーシック GPT ディスク, 512e (論理セクタ 512 B) | **検証済み**。Windows 11 評価版 (26300) のシステムディスクを VSS 経由で複製し、複製のみで起動することを VMware で確認 (下記)。ホスト上の VHDX テストも通る |
| 4Kn (論理セクタ 4096 B) | **検証済み (VHDX)**。4Kn VHDX で partmove の移動と 4Kn → 4Kn の複製が通る。物理 4Kn ディスクでは未検証 |
| MBR ディスク | **拒否**。`disk N is an MBR disk` と分かりやすく失敗する。GPT 前提の設計のため対応しない (MBR のシステムは先に `mbr2gpt` で GPT 化する) |
| ダイナミックディスク (LDM)・Storage Spaces | **拒否**。GPT タイプ GUID / MBR タイプバイトで検出し `dynamic disks are not supported` / `Storage Spaces are not supported`。ボリュームが他のディスクにまたがりうるメタデータをツールが解釈しないため (単体テストで網羅。実ディスクでの確認はこの Windows では `convert dynamic` が使えず未実施) |
| 論理セクタサイズが違う複製 (512 ↔ 4Kn) | **拒否**。GPT と NTFS ブートセクタの LBA は論理セクタ単位のため |
| Windows 10 | **未検証** (拒否はしない)。Microsoft が Windows 10 評価版 ISO の公開を終了しており、検証用イメージを公式に入手できなかった |
| Intel RST / VMD (RAID モード) 配下の NVMe | **未検証**。ディスク番号の列挙や IOCTL が通るか未確認 |
| 物理ディスク全般 | **未検証**。VHDX と VMware 仮想ディスクでは検証済み |

# 検証

| 層 | 内容 | 実行 |
|---|---|---|
| モデル検査 | `spec/PartMove.tla` (partmove のアルゴリズム) を TLC で全状態探索。任意時点のクラッシュ、チャンク内セクタの任意順・部分書き込みを含む。不変条件 JournalSound / SourceIntact / MountableIsWhole / Done と終了性 | `java -cp tla2tools.jar tlc2.TLC -config spec/Right.cfg spec/PartMove.tla` (他に Left / Big / BigLeft / RightSmallChunk) |
| 反例確認 | チャンク > 距離 (`BugChunkTooBig.cfg`)、タイプ変更なし (`BugNoHide.cfg`) で TLC が違反を検出することを確認 | 同上 |
| ステートフル PBT | `tests/pbt.rs`: インメモリディスクに操作数ベースのクラッシュ注入 (破れた書き込み、GPT/ジャーナルは原子的に反映 or 未反映)。crash/resume/偽ジャーナル/再計画のランダム列の各ステップで TLA+ と同じ不変条件、最後に完走 (liveness) | `cargo test --release` |
| PBT | `tests/clone_pbt.rs`: GPT の生成→書き込み→両コピーの解析が元と一致、ヘッダ/エントリ 1 バイト破損の検出、小さすぎる宛先の拒否、ビットマップ→ラン変換が立っているビットを過不足なく覆う、NTFS ブートセクタ解析 (spc 全 256 値)、`copy_extents` が範囲外を書かない・書き込み化けを verify で検出、読むたびに変わるクラスタ (VSS ストアのモデル) を除外すれば verify が通り、除外しなければ失敗する | `cargo test --release` |
| PBT (`--grow-c`) | `tests/layout_pbt.rs`: ランダムな配置 (GPT スロット順 ≠ ディスク上の順、アライメント外れのパーティション含む) と宛先容量で、重なりなし・使用可能 LBA 内・ディスク上の順序/サイズ/GUID/属性を保持・C とそれより前は不動・後ろは同じ量 (アライメント単位の倍数で最大) だけ移動・同容量なら恒等・収まらない/C 不明/元が重なっている場合はエラーで拒否。GPT への書き込み→解析が計画と一致し他のバイトは不変。hidden sectors の書き換えが 0x1C..0x20 以外を変えない | `cargo test --release` |
| ユニット+PBT | `tests/confirm.rs`: 確認トークン (シリアル末尾 4 桁、シリアル無しなら容量) の導出と照合、非対話 stdin や不一致での拒否、`--yes`/`--log` の解析、ストレージデスクリプタと識別情報の表示、実行ログのレコードと時刻 | `cargo test --release` |
| ミューテーション | gpt/clone: 202 個中 caught 186、無限ループによる timeout 12、ビルド不能 4、**見逃し 0** | `cargo mutants --file src/gpt.rs --file src/clone.rs`、partmove 側は `--file src/engine.rs --file src/guid.rs` |
| VHDX (partmove) | `tests/vhdx-test.ps1`: 4 GB VHDX に `C | 回復 | D` を再現 → 縮小 → スライド → 拡張 → ハッシュ照合 + chkdsk。`-CrashTest` で途中 kill → resume。`-SectorSize 4096` で 4Kn VHDX 上でも同じテスト (512e と 4Kn の両方で確認済み) | 管理者 pwsh で `pwsh -File tests\vhdx-test.ps1 [-CrashTest] [-SectorSize 4096] [-Dir <作業フォルダ>]` (既定 `X:\disk-manage-testenv`。システムディスク以外に置く) |
| VHDX (ssdclone) | `tests/clone-vhdx-test.ps1`: partmove のテスト VHDX (マウント中、VSS 経由) を 5 GB の空 VHDX へ複製 → 元を外して複製をオンライン → 全ファイルのハッシュ照合 + chkdsk (512e → 512e と 4Kn → 4Kn で確認済み) | 管理者 pwsh で `pwsh -File tests\clone-vhdx-test.ps1 [-Dir <作業フォルダ>]` (vhdx-test と同じフォルダ) |
| VHDX (拒否) | `tests/refuse-vhdx-test.ps1`: MBR ディスク、512 ↔ 4Kn の複製、ダイナミックディスクを両ツールが `--apply` でも拒否し、ディスクが無傷 (ジャーナルも残さない) ことを確認 | 管理者 pwsh で `pwsh -File tests\refuse-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VMware 起動 | `tests/vmware/boot-test.ps1`: ホストで Windows 11 を DISM 展開した 40 GB ディスク (ESP, MSR, C, 回復, Data) を VMware で起動。ゲスト自身が稼働中のシステムディスクを 48 GB の空ディスクへ `ssdclone` → 電源断 → 元ディスクを外して複製だけで起動 → ゲスト内でディスク GUID・パーティション配置・ファイルハッシュ (複製直前に書いた 64 MiB と、`FilesNotToSnapshot` に登録したファイルを含む)・`Repair-Volume -Scan`・WinRE・シャドウコピーが持ち込まれていないこと・複製上で VSS スナップショットが作れることを確認。複製の直後には `vssadmin list writers` で全ライターが Stable / No error であることを確認。`-GrowC` では `--grow-c` で複製し、C より後ろのパーティションがちょうど 8 GiB 後ろへ移ったこと、移動した NTFS の hidden sectors、WinRE (reagentc / ReAgent.xml / BCD)、回復パーティションの `Repair-Volume -Scan`、C を空きいっぱいまで拡張した後の `Repair-Volume -Scan` も確認 | 管理者 pwsh で `pwsh -File tests\vmware\boot-test.ps1`。ssdclone を直した後は Windows を作り直さず `pwsh -Command "& tests\vmware\boot-test.ps1 -Stage payload,clone,boot"` (`--grow-c` の確認は `-GrowC` を付ける。payload 段でゲストに伝わる) |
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

`--decrypt` の結果 (同日、VMware、`-BitLocker data` と `-BitLocker os`): PASS。
`-BitLocker data` は Data ボリュームを、`-BitLocker os` は Data + OS ボリュームを used-space-only で
暗号化 (Data は回復パスワード、C: は TPM がないのでパスワード保護 + ポリシー変更、XtsAes256)
したまま複製 → 複製のみで起動 → ハッシュ 8 件一致・C/Data とも NoErrorsFound・両ボリュームとも
解除なしでそのままマウントされ FullyDecrypted・複製上で BitLocker の再有効化も成功。
元ボリュームの末尾 (FVE メタデータ領域) はゼロ埋め、バックアップブートセクタは所定の位置に
書き戻される。暗号化した OS ボリュームの複製・読み戻し照合は BitLocker の復号が効くぶん遅い
(この環境では約 40 分)。

デュアルブートでの `allocate` (2026-10-25, `tests/vmware/dualboot-test.ps1`): PASS。ユーザー環境と同じ
`MSR | EFI | C: Win11 | 回復 | D: 2 つ目の Windows | 回復` (SATA, UEFI, GPT, 110 GB) で、稼働中の Windows 11 から
D: → C: へ 30 GiB を CLI と実物の GUI (WebView2 の CDP 経由で操作) の両方で移した。2 つ目の Windows は Win7 の
メディアがないため Windows 10 評価版で代用。D: にページファイルがある間は事前チェックが拒否すること、
C: 40 → 70 GiB、ハッシュ 235 件一致、両ボリュームとも NoErrorsFound、WinRE が移動先で有効、移動した D: から
Windows 10 が起動しパーティション GUID が不変であることを確認。BCD は GUID でパーティションを指すため修正は不要。
この検証で、回復パーティションの移動後に `reagentc /enable` が失敗する不具合 (ReAgent.xml が旧オフセットを持つ)
を見つけ、`reagentc /setreimage` を先に行うよう修正した。失敗した実行は `partmove resume` で完走した。

WinRE の再有効化 (2026-10-26, `-Stage winre`): PASS。Windows のセットアップが入れた WinRE は
`reagentc /disable` でイメージが `C:\Windows\System32\Recovery` に戻り、回復パーティションが空になる。
v0.3.2 はそこへ `/setreimage` して「指定されたパスに有効なイメージが見つかりませんでした」で止まった
(実機で発生、journal は done=4)。素の `/enable` も頼れない: C: に空きがあると C: 自身に置き、
別の回復パーティションに古い WinRE があるとそちらを拾って 0x64e で失敗する。v0.3.3 からは
イメージを移動先の回復パーティションへコピーし直してから `/setreimage` + `/enable` し、有効化を
確かめてから System32 側を消す。VM で v0.3.2 の失敗を再現し、v0.3.3 の `resume` で WinRE が
移動先で有効になり C: が広がること、再起動後も有効なことを確認。

VMware テストの前提: VMware Workstation 15.5 以降 (Hyper-V 有効のホストでは WHP 経由で動く)、
Windows 11 評価版 ISO (`-Iso`)、`-Dir` (既定 `X:\Virtual Machines\ssdclone-test`) に約 60 GB。
Windows 11 の TPM/セキュアブート要件は DISM 展開なので問われない。

CI (GitHub Actions): push / PR ごとに `windows-latest` で `cargo test --release` と `cargo clippy`
(既存の警告が片付くまでは報告のみで失敗にしない)、Linux で TLC (tla2tools.jar v1.7.4 固定) による
全設定の検査を回す。Bug* の 2 設定は終了コードではなく、狙った不変条件 (SourceIntact / MountableIsWhole)
の違反が出ることを確認する。ローカルでは `pwsh -File spec/tlc.ps1 [-Jar <tla2tools.jar>]` で同じ検査になる。
VHDX / VMware のテストは管理者権限と仮想ディスクが要るので CI では回さない。リリースの zip は
`v*` タグの push で CI がビルドする (静的 CRT)。

# 構成

```
src/
  lib.rs, engine.rs, guid.rs   partmove の中核 (Win32 非依存。インメモリディスクでテスト)
  gpt.rs, clone.rs             GPT の解析/生成、NTFS ビットマップ→範囲、範囲コピー + verify
  layout.rs                    ssdclone --grow-c の配置計画、NTFS hidden sectors の書き換え
  bitlocker.rs                 BitLocker ボリュームの判定、拒否時に表示する手順
  confirm.rs, runlog.rs        --apply 前の宛先確認プロンプトと実行ログ
  win.rs                       Win32 (ディスク/ボリューム IOCTL、特権)
  vss.rs                       VSS リクエスター (IVssBackupComponents: スナップショットセット、ライター)
  alloc.rs                     partmove allocate の複合ステップ計画・ジャーナル・再開
  json.rs                      --json のイベント出力 (docs/json-protocol.md)
  pagefile.rs                  ページファイル設定 (PagingFiles) の判定と partmove pagefile --off の変更内容
  main.rs                      partmove CLI
  bin/ssdclone.rs              ssdclone CLI
gui/                           disk-manage-gui (Tauri v2。gui/ui/ は素の HTML/CSS/JS、CLI を --json で呼ぶ)
installer/                     Inno Setup のインストーラー (setup.iss、ウィザード画像)。scripts/build-installer.ps1 でビルド
examples/vss_probe.rs          VSS リクエスターのホスト確認用
spec/                          TLA+ 仕様と TLC 設定
tests/                         PBT (Rust) と VHDX / VMware の結合テスト (PowerShell)
```

# ライセンス

次のいずれかを選んで利用できます。

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) または <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT License ([LICENSE-MIT](LICENSE-MIT) または <https://opensource.org/licenses/MIT>)

明示的に別段の表明をしない限り、あなたが本プロジェクトへの取り込みを意図して提出したコントリビューションは、
Apache-2.0 ライセンスの定義に従い、追加の条項や条件なしに上記のデュアルライセンスで提供されるものとします。
