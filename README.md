# disk-manage

English: [README.en.md](README.en.md) ・ 途中で止まったとき: [docs/recovery.md](docs/recovery.md)

Windows 用のディスク操作 CLI 2 本と、それを包む GUI (Rust)。

| ツール | できること |
|---|---|
| `partmove` | GPT パーティションをデータごと同じディスク上の別の位置へスライドする。`C | 回復 | D` の並びで D を縮めて C を広げる、など Windows 標準機能ではできない配置換え用 |
| `ssdclone` | 起動中の Windows のシステムディスクを、そのまま別の SSD へ複製する (SSD 移行用) |
| `disk-manage-gui` | 上の 2 本を `--json` で呼ぶ GUI。ディスク一覧・作成/削除/フォーマット・縮小/拡張・コピー・分割/結合・MBR⇔GPT 変換 (システムディスクの MBR→GPT を含む)・消去/復元・プロパティ (ドライブ文字/ラベル/タイプ/属性。GPT 属性ビットと MBR タイプ/アクティブの両方)・OS の移行・パーティションの移動 (起動時実行つき)・「C: を広げる」・中断した作業の再開・WinPE ブートメディアの作成・ファイルシステム検査 (chkdsk/サーフェススキャン/修復)・ファイルシステム変換 (FAT32⇔NTFS)・クラスタサイズ変更・イメージへのバックアップと復元 (全量/増分、チェーンの表示と検証つき)・予約バックアップ (タスクスケジューラへの登録・一覧・今すぐ実行・削除) を、画面ごとの説明つきウィザードで行う |

> [!WARNING]
> **実験段階です (v0.x)。** 正しさはモデル検査・プロパティベーステスト・ミューテーションテスト・
> VHDX・VMware で検証していますが、**物理ディスクでの実績はまだ少数です** (システムディスクでの
> `allocate` (C: を広げる) 2 件と、USB の SD カードでの `move`・`allocate`・`ssdclone`。起動時実行・
> WinPE ブートメディア・システムディスクの GPT 変換は VMware のみ。下記「検証」の「実機」)。
> 使う前に必ずバックアップを取ってください。既知の制限は [Issues](../../issues) にあります。
>
> **本ソフトウェアは無保証です。データ消失を含め、使用によって生じたいかなる損害についても
> 作者は責任を負いません。すべて自己責任でご利用ください。**

## できること

AOMEI Partition Assistant や EaseUS Partition Master、MiniTool Partition Wizard のような市販のパーティション
管理ソフトが有料版で提供している操作のうち、よく困るものを無料・オープンソースで、**Windows を起動したまま**
(再起動して専用環境に入らずに) 行うことを目指しています。

| 機能 | 内容 | 市販ソフトでの呼び名の例 |
|---|---|---|
| **C: を広げる** | `C: | 回復 | D:` のように C: の後ろに別のパーティションがあっても、D: の空きを C: へ回す。間の回復パーティションと D: を後ろへずらし、WinRE も移動先で有効に戻す | 空き領域の割り当て / パーティションのサイズ変更・移動 |
| **パーティションを移動** | パーティションをデータごと同じディスク上の別の位置へスライドする (GUID はそのままなので BCD も無修正) | パーティションの移動 |
| **作成・削除・フォーマット** | 空き領域に GPT パーティションを作ってフォーマット・ドライブ文字の割り当てまで行う、パーティションを消す、ファイルシステムを上書きする | パーティションの作成 / 削除 / フォーマット |
| **パーティションのコピー** | 1 つのパーティションを、別のディスクの空き領域へ複製する。NTFS なら VSS スナップショットから使用中クラスタだけを読み、複製後に読み戻し照合する | パーティションのコピー |
| **バックアップ・復元** | パーティションの使用中クラスタだけを独自形式のイメージファイルへ保存 (NTFS。稼働中の C: も VSS 経由)。別ディスクの空き領域へ新しいパーティションとして、または既存パーティションへの上書きで復元する | バックアップ / イメージの復元 |
| **予約バックアップ** | タスクスケジューラに登録して、パーティションを毎日・毎週イメージへバックアップする (全量/増分の自動切り替え、チェーン数の保持上限つき)。一覧・今すぐ実行・削除は GUI の「予約バックアップ」から | スケジュールバックアップ |
| **分割・結合** | フォルダを指定してパーティションを 2 つに分ける (後ろを縮めて新しいパーティションを作り、フォルダを移す)。隣り合う 2 つを 1 つにまとめる (後ろの中身をフォルダに移して消し、前を広げる)。ファイルは 1 つずつコピー・SHA-256 照合してから元を消す | パーティションの分割 / 結合 |
| **パーティションの縮小・拡張** | NTFS パーティションをその場で縮小・拡張する。ファイルシステムと GPT エントリをいっしょに変え、拡張は直後の空き領域に限る | パーティションのサイズ変更 |
| **MBR ⇔ GPT 変換** | データディスクのパーティション形式を、中身を消さずに切り替える。MBR の論理パーティションも位置を変えずに GPT 化できる。途中で落ちてもディスクは読め、再実行で完了する。稼働中の Windows のシステムディスクは MBR → GPT (UEFI 化) のみ、Windows 標準の mbr2gpt に変換を任せて前後のチェックと検証を行う (実験的、CLI) | MBR/GPT 変換 (データ損失なし) / システムディスクの GPT 変換 |
| **消去・復元** | パーティションやディスク全体を 0 で上書きして消去する (読み戻し検査・TRIM つき)。削除したパーティションの痕跡を空き領域から探して書き戻す | ディスク・パーティションの消去 / パーティションの復元 |
| **OS を SSD/HDD に移行** | 起動中の Windows のシステムディスクを VSS スナップショットから別のディスクへ複製し、そのまま起動できるようにする。複製先を大きくするなら C: を広げて複製 (`--grow-c`)。BitLocker のデータボリュームは暗号化したまま複製、C: は解除なしで平文として複製 (`--decrypt`) (実験的) | OS の移行 / ディスクのクローン |
| **ページファイルの移動** | D: のページファイルが縮小を邪魔するとき、C: へ移して再起動するところまで GUI のボタンで行う | — |
| **起動時実行 (実験的)** | 稼働中の Windows では動かせない移動・領域の割り当て (C: を含む) を予約し、次の 1 回の再起動で WinRE を元にしたイメージから実行して Windows に戻る | PreOS モード |
| **WinPE ブートメディア (実験的)** | ローカルの WinRE から、partmove/ssdclone 入りの起動可能な WinPE を作る。Windows が起動しないときの rescue 環境。UEFI・x64 専用 | — |
| **中断した作業を再開** | すべての手順を 1 本のジャーナルに記録し、電源断やエラーで止まっても続きから再開する | — |
| **ドライブ文字・ラベル・属性** | ドライブ文字の割り当て/削除、ボリュームラベル、GPT パーティションタイプ・属性ビット (隠し/読み取り専用/自動マウントなし)、MBR タイプバイト・アクティブフラグの変更 | ドライブ文字の変更・ラベルの変更・パーティション属性 |
| **アライメント確認** | 各パーティションが 1 MiB / 4 KiB 境界上にあるか調べ、ずれていれば修正する `move` コマンドを提示する | アライメントの確認 |
| **ファイルシステムの検査・修復** | パーティションのボリュームに chkdsk を読み取り専用で実行し結果を返す (`check`)。`--surface` はパーティション全域を読み取って読めない範囲を一覧、`--repair --apply --yes` で chkdsk /f | エラーチェック / 修復、サーフェステスト |
| **ファイルシステム変換** | FAT/FAT32 → NTFS は convert でインプレース (`fsconvert --to ntfs`、不可逆)。NTFS → FAT32 は検証つき退避 → 再フォーマット → 戻し (`--to fat32 --stage`、journal + resume つき) | ファイルシステムの変換 |
| **NTFS クラスタサイズ変更** | NTFS パーティションのクラスタサイズを、全ファイルを別ボリュームへ退避 → 再フォーマット → 戻す、の 3 工程で変える (`recluster`)。GPT・ラベル・ドライブ文字はそのまま | クラスタサイズの変更 |
| **ディスク一覧** | ディスクとパーティションの配置・種類・使用率を図で表示する | ディスクマップ |

安全のための仕組み:

- `--apply` を付けるまでは計画を表示するだけで、何も書き込まない。書き込む前に、対象ディスクのシリアル番号の
  末尾を入力して確認する (番号の打ち間違い防止)。
- パーティションの移動は、移動先が移動元と重なっていても、どこで止まっても未コピーのデータを壊さない
  順序と幅でコピーする。移動中のパーティションは Windows がマウントしない専用の種類にしておく。
- OS の移行 (複製) は、コピーした範囲をすべて読み戻して照合する。
- 事前チェック (BitLocker・ページファイル・休止ファイル・縮小可能量など) で 1 つでも問題があれば、理由と
  対処を出して何も触らない。
- 正しさは TLA+ のモデル検査、プロパティベーステスト、VHDX と VMware の仮想マシンでの通し試験で確かめている
  (下記「検証」)。

まだできないこと (GUI の「今後追加予定」): 作成・削除・フォーマット単独操作の起動時実行 (CLI 自体に PreOS がまだなく、移動・allocate だけが起動時実行に対応。分割・結合は CLI の `--preos` で可能、実験的)、システムディスクの GPT → MBR 変換
(MBR → GPT 方向は GUI・CLI どちらでも可能。データディスクは [`partmove convert`](#convert-mbr--gpt-変換) で両方向可能)、NTFS のオフライン縮小 (`partmove ntfs-shrink`、CLI のみでまだ実験段階)。これらは今のところ Windows 標準の
「ディスクの管理」や市販ソフトを使ってください。

製品名は各社の商標です。本ソフトウェアはそれらの製品とは無関係です。

## 利用例: D: の空きで C: を広げる (実機)

SATA SSD 480 GB のシステムディスクで、D: (195 GB) から C: (283 GB) へ 20.4 GB (19 GiB) を移した例です。
Windows 11 を使いながら、約 27 分で終わりました (v0.3.2 で途中のステップが失敗した件は v0.3.3 で修正済み。
下記「検証」の「実機」)。

1. **計画の確認。** 上が今の配置、下が実行後の配置です。動く領域が破線で示され、実行する手順が番号順に並びます。

   ![計画の確認画面](docs/images/allocate-1-plan.png)

2. **実行中。** 全体と各ステップの進捗、速度、残り時間が出ます。D: のデータを後ろへコピーしている間も Windows は
   普通に使えます。

   ![実行中の画面](docs/images/allocate-2-running.png)

3. **終盤。** 回復パーティションを移したあと、Windows 回復環境を有効に戻し、最後に C: を広げます。

   ![回復環境を再有効化している画面](docs/images/allocate-3-winre.png)

4. **完了後。** C: が 303 GB、D: が 174 GB になりました (GUI は 10 進の GB で表示します。
   エクスプローラーでは C: は 282.5 GB と表示されます)。

   ![完了後のディスク一覧](docs/images/allocate-4-done.png)

## 利用例: コマンドラインで C: をさらに 20 GiB 広げる (実機)

上と同じディスクで、続けて CLI から D: → C: へ 20 GiB を移した例です (v0.3.3、28.5 分)。
**管理者として開いたターミナル**で実行します。ログはそのまま載せています (シリアル番号のみ伏せ字)。

**1. まず `--apply` なしで計画を確認します。** ディスクには何も書き込みません。稼働中の Windows が入った
ディスクには `--allow-system-disk` が必要です。

```
> partmove allocate 0 --from 5 --to 3 --size 20G --allow-system-disk
plan: take 20.00 GiB off #5, give to #3
  [ok] サイズ: 20480 MiB
  [ok] パーティション: #3 <- #5
  [ok] 移動するパーティション: #4, #5
  [ok] WinRE: the live WinRE partition moves; it is disabled first, re-enabled and verified after
  [ok] 縮小側のファイルシステム: #5: NTFS
  [ok] 拡張側のファイルシステム: #3: NTFS
  [ok] BitLocker: not present on moved partitions
  [ok] 実行中の Windows: not moved
  [ok] ページファイル: not on moved volumes
  [ok] 縮小可能な量: 25455.5 MiB available, 20480.0 MiB requested
  the donor can release at most 24.86 GiB
   1. reagentc /disable   (recovery partition #4 is the live WinRE)
   2. shrink #5: 162.38 GiB -> 142.38 GiB   (Resize-Partition)
   3. move #5 right 20.00 GiB   (journaled copy)
   4. move #4 right 20.00 GiB   (journaled copy)
   5. reagentc /setreimage + /enable    (recovery partition #4 at its new home; Winre.wim copied back first if /disable took it off)
   6. extend #3: 282.52 GiB -> 302.52 GiB   (Resize-Partition)
target disk 0: KIOXIA-EXCERIA SATA SSD (rev SBFA1b.1)
  serial  : ********K0W5
  size    : 480 GB  (480,103,981,056 bytes = 447.13 GiB)
  bus     : SATA
  ** this disk holds the running Windows **
  contents: GPT, 6 partitions
    #1   msr        128.0 MiB @     0.0 MiB
    #2   efi        100.0 MiB @   129.0 MiB  (no letter)
    #3   data      282.52 GiB @   229.0 MiB  C:\
    #4   recov       1.19 GiB @  282.74 GiB  (no letter)
    #5   data      162.38 GiB @  283.93 GiB  D:\
    #6   recov      846.0 MiB @  446.30 GiB  (no letter)
dry run: nothing written (add --apply)
```

**2. `--apply` を付けて実行します。** 同じ計画とディスク情報を表示したあと、シリアル番号の末尾 4 桁
(この例では `K0W5`) の入力を求めます。この例ではスクリプトから起動したため `--yes` で省略しています。
進捗は標準エラーに出ます (`copy` の行は 1 行を上書きしながら更新され、下は各ステップの最後の値です)。

```
> partmove allocate 0 --from 5 --to 3 --size 20G --allow-system-disk --apply
  (計画とディスク情報は 1. と同じ)
run log: C:\ProgramData\disk-manage\logs\partmove.log
step 1/6: reagentc /disable   (recovery partition #4 is the live WinRE) running
step 1/6: reagentc /disable   (recovery partition #4 is the live WinRE) done
step 2/6: shrink #5: 162.38 GiB -> 142.38 GiB   (Resize-Partition) running
step 2/6: shrink #5: 162.38 GiB -> 142.38 GiB   (Resize-Partition) done
step 3/6: move #5 right 20.00 GiB   (journaled copy) running
copy 100%  145793.0 MiB  87 MiB/s
step 3/6: move #5 right 20.00 GiB   (journaled copy) done
step 4/6: move #4 right 20.00 GiB   (journaled copy) running
copy 100%  1217.0 MiB  1 MiB/s
step 4/6: move #4 right 20.00 GiB   (journaled copy) done
step 5/6: reagentc /setreimage + /enable    (recovery partition #4 at its new home; Winre.wim copied back first if /disable took it off) running
step 5/6: reagentc /setreimage + /enable    (recovery partition #4 at its new home; Winre.wim copied back first if /disable took it off) done
step 6/6: extend #3: 282.52 GiB -> 302.52 GiB   (Resize-Partition) running
step 6/6: extend #3: 282.52 GiB -> 302.52 GiB   (Resize-Partition) done
done in 1712s
```

D: (使用中のデータ 145,793 MiB) の移動が時間の大半で、SATA SSD 上で約 87 MiB/s でした。

**3. 結果。** 実行ログ (`%ProgramData%\disk-manage\logs\partmove.log`) の最後に結果が残ります。

```
allocate disk 0: take 20.00 GiB from #5, give to #3
confirmed: --yes
2026-10-26T02:05:39Z result: ok (1712 s)
```

| | 実行前 | 実行後 |
|---|---|---|
| C: | 282.52 GiB (空き 36.1 GiB) | **302.52 GiB** (空き 56.1 GiB) |
| D: | 162.38 GiB | 142.38 GiB (データはそのまま) |
| 回復パーティション | 282.74 GiB の位置 | 302.74 GiB の位置。WinRE は有効のまま |
| `Repair-Volume -Scan` | | C:, D: とも NoErrorsFound |

途中で止まった場合は、`partmove resume --apply --allow-system-disk` (または GUI の「中断した作業を再開」) で
続きから実行できます。ほかの操作や起動時実行が止まったときの手順は [docs/recovery.md](docs/recovery.md) に
まとめてあります。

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

### 新しいバージョンの確認 (GUI、v0.6.4 以降)

GUI は起動のたびに、新しいバージョンが出ていないかを確認します。

- 読むのは[最新リリース](../../releases/latest)にある署名付きの更新情報 (`release-manifest-v2.txt` と
  署名の `release-manifest-v2.sig`、合わせて 1 KB ほど) だけです。署名 (ECDSA P-256) を GUI に組み込まれた
  公開鍵で確かめ、製品名・配布元・リリース番号・有効期限も確かめてから、バージョンを比べます。どれか一つでも
  合わない更新情報は使いません。
- 新しいバージョンがあると、タイトルバーのバージョン表示の横に「vX.Y.Z があります」と出ます。
  クリックするとバージョン情報が開き、そこからリリースページをブラウザで開けます。
- ダウンロードやインストールは自動では行いません。インストーラーは手で実行してください
  (実行中の操作や中断した作業は先に終えてください)。
- 通信には Windows の WinHTTP を使い、システムのプロキシ設定と証明書ストアに従います。送るのは
  通常の HTTPS 要求 (User-Agent `disk-manage/<バージョン>`) だけです。CLI (partmove / ssdclone) は通信しません。
- 確認をやめるには、バージョン表示をクリックして「起動時に新しいバージョンを確認する」をオフにします。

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
partmove align-check <disk#>
partmove move <disk#> <partition#> (--to <offset> | --by <+/-size>) [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>]
partmove resume [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>]
partmove letter <disk#> <partition#> (--set <X> | --remove) [--apply] [--allow-system-disk] [--yes] [--log <file>]
partmove label <disk#> <partition#> <label> [--apply] [--allow-system-disk] [--yes] [--log <file>]
partmove set-type <disk#> <partition#> --type <data|recovery|esp|msr|GUID|0xHH> [--force-system] [--apply] [--allow-system-disk] [--yes] [--log <file>]
partmove set-attr <disk#> <partition#> [--hidden on|off] [--read-only on|off] [--no-automount on|off] [--active on|off] [--force-system] [--apply] [--allow-system-disk] [--yes] [--log <file>]
```

- サイズはバイト数か K/M/G/T 付き (2 進)。`--by 600M` など
- ベーシック GPT ディスクのみ。MBR・ダイナミックディスク・Storage Spaces は拒否
  ([対応環境](#対応環境))。`set-type` と `set-attr --active` だけは MBR ディスクにも
  対応する (「ドライブ文字・ラベル・タイプ・属性」節)
- Windows の入ったディスクは `--allow-system-disk` なしでは拒否
- ジャーナルは**移動対象と別のディスク**に置くこと (例 `--journal X:\partmove.journal`)
- 途中で止まったら同じ `--journal` で `resume --apply`
- 移動するボリュームはロックできる (開いているファイルがない) 必要がある。C: 自体は動かせない
- 中身が NTFS なら、コピーするのは NTFS の割り当てマップが使用中とするクラスタ
  (+ 先頭のブートセクタと末尾のバックアップブートセクタがある領域) だけ。割り当てマップは
  ロック + ディスマウントした静止したボリュームのディスク上 `$Bitmap` から読む。使用量の
  少ない大きなパーティションほど大幅に速くなる。NTFS でない、ビットマップが読めない、
  ダーティフラグが立っているなど判断が付かない場合は従来どおり全体をコピーする
  (迷ったら多めにコピーする)。
  進捗表示の全体量は実際にコピーするバイト数なので、使用量だけのときは
  パーティション長より小さく表示される

## allocate (D: → C: へ容量を移す)

上記 3 工程 (縮小・スライド・拡張) を 1 コマンドにまとめる。C: を使いながら起動したまま
D: の空きを C: へ回せる:

```
partmove allocate <disk#> --from <part#> --to <part#> --size <n> [--journal <file>] [--apply] [--allow-system-disk] [--yes] [--log <file>] [--json]
```

- `--from` が `--to` より後ろにあることが前提。`C | 回復 | D` なら `--from D --to C` で、
  間に挟まった回復・MSR などの NTFS でないパーティションは自動で右へスライドされる
- 間にある既存の空き領域は先に使う (各ギャップは 1 MiB 単位に切り捨て)。各パーティションは
  「`--size` − 自分より前の空きの合計」だけ右へずれるので、ずれ幅はパーティションごとに
  違い、空きだけで足りるパーティションは動かない。ドナーが縮めるのもその差分だけなので、
  空きでまかなえるときは縮小ステップ自体が出ない (ドナーは無傷のまま)
- 手順は (必要なら WinRE 無効化) → (空きで足りなければ `--from` を縮小) → 実際に動く
  パーティションを右へ移動 → `--to` を拡張 → (無効化したら WinRE 再有効化)。
  1 本のジャーナルで全部まとめて管理し、どの途中で落ちても同じ `--journal` の
  `resume --apply` で続きから再開する。再開時はまず全ステップのパーティション GUID を
  現在のディスクと照合してから動くので、壊れた/別のディスクのジャーナルは何も実行せず
  拒否される
- ドナーのパーティション GUID は変えずに移動するので、ドナーに別の Windows が入っている
  デュアルブート構成でも BCD の指す先は変わらない (BCD は GUID でパーティションを特定する)
- 実行前チェック: ベーシック GPT、NTFS (拡張するターゲット、および実際に縮小するときだけ
  ドナー)、動くパーティションが BitLocker で暗号化されていないこと (縮小・拡張するだけのドナーとターゲットはロック解除済みなら可。下記「BitLocker / デバイスの暗号化」)、実際に動くボリュームにページファイル/休止/スワップファイルが
  載っていないこと、ターゲットがシステムボリュームでも良いが移動対象ではないことなど。
  ドナーの縮小可能量 (`Get-PartitionSupportedSize`) は既存の空きで足りない分だけを
  見る。NG なら理由を出して何も触らずに拒否する。要求がこのオンライン下限を
  超えたときは、「何が移動できないせいで止まっているか」をボリュームごとに診断して
  一覧にする: そのドライブ上のページファイル (使用中の大きさ付き)、システム
  ドライブの `hiberfil.sys` (休止状態・高速スタートアップ用)、そのボリュームに置かれた
  システムの復元ポイントの記憶域 (VSS シャドウ コピー) とサイズ。GUI は各項目に対処
  ボタンを出す (ページファイルを移す→再起動、休止状態をオフにする、復元ポイントを
  削除する — 削除した復元ポイントは元に戻せない)。対処後は「もう一度チェック」で
  縮小可能量を測り直す。どのファイルが残っているか (「最後の移動できないファイル」) は
  特定しない — Windows が確実に報告する手段がないため、分かるものだけを挙げて
  「これ以外は特定できません」と明示する。移動できないファイルの先まで縮める
  オフライン処理は今後の予定 (issue #13)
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
- 休止状態ファイル (`hiberfil.sys`) が下限を支えているときは、休止状態を無効にして
  ファイルを削除する:

  ```
  partmove hibernate                           # hiberfil.sys の有無とサイズを表示
  partmove hibernate --off [--apply]           # 削除し、休止状態と高速スタートアップを無効化
  ```

  `powercfg /h off` と同じ効果だが、子プロセスを起こさず Windows の公開 API
  (`CallNtPowerInformation`) で行う。即時反映で再起動は要らない
- 復元ポイント (シャドウ コピー) の記憶域が下限を支えているときは、そのボリュームの
  シャドウ コピーをすべて削除する:

  ```
  partmove shadows                             # ボリュームごとの記憶域を表示
  partmove shadows --delete D: [--apply]       # D: に置かれたシャドウ コピーを全て削除
  ```

  **削除した復元ポイントは元に戻せない** (コマンドと GUI のボタンはどちらも確認を求める)。
  VSS の管理 API 経由で行い、`vssadmin` には頼らない
- 回復パーティション (稼働中の WinRE) を動かすときは、先に `reagentc /disable` し、移動後に
  有効へ戻す。Windows のセットアップが入れた WinRE は無効化でイメージ (`Winre.wim`) が
  `C:\Windows\System32\Recovery` へ戻り回復パーティションが空になるので、イメージを移動先へ
  コピーし直してから `reagentc /setreimage` + `/enable` し、有効になったことを確かめてから
  System32 側のコピーを消す。回復パーティションの空きが足りなければ何も変えずに止める
  (v0.3.2 までは、ここで「指定されたパスに有効なイメージが見つかりませんでした」と失敗した。
  v0.3.3 を入れて `resume` (GUI の「再開」) すれば続きから完走する)
- `--json` で計画・各ステップ・進捗を機械可読で出力する (GUI が使う。[docs/json-protocol.md](docs/json-protocol.md))

## create / delete / format (作成・削除・フォーマット)

GPT ディスクの空き領域にパーティションを作る、既存のパーティションを消す、
ファイルシステムを上書きするコマンド (CLI のみ):

```
partmove create <disk#> --size <n> [--offset <o>] [--type data|esp|msr|recovery] [--fs ntfs|fat32|exfat|none] [--label <l>] [--letter <X>|--no-letter] [--apply] ...
partmove delete <disk#> <part#> [--force-system] [--apply] ...
partmove format <disk#> <part#> --fs ntfs|fat32|exfat [--label <l>] [--full] [--force-system] [--apply] ...
```

- 3 つとも他のコマンドと同じく、`--apply` がない限り何を書くかを表示するだけ (dry run)。
  `--apply` は宛先のシリアル確認と実行ログに従う
- `create`: `--offset` 省略なら `--size` (MiB に切り上げ) が入る一番手前の空き領域を選ぶ。
  位置・長さは必ず 1 MiB 単位。`--type` は GPT タイプ、`--fs` 省略時は NTFS
  (ESP なら FAT32、MSR なら none)。`--letter` でドライブ文字を指定、`--no-letter` で
  割り当てない (GPT の属性にも記録される)。ベーシック GPT 以外 (MBR・ダイナミック・
  Storage Spaces) は他と同じく拒否
- `delete`: マウント中のボリュームは先にロックして dismount してから GPT エントリを消す
- `format`: パーティション上のボリュームを FMIFS の `FormatEx` でフォーマットする
  (format.com や diskpart は使わない)。`--full` で完全フォーマット (既定はクイック)
- `delete`/`format` は ESP・MSR・回復パーティション、ページファイルや BitLocker のある
  パーティションを `--force-system` なしでは拒否する。ただし**動作中の Windows 自身の
  パーティションと、その Windows が起動した ESP はフラグを付けても絶対に触らない**
- これら 3 つは 1 回のパーティションテーブル書き換えで終わるのでジャーナルは書かない
  (クラッシュしても resume の対象ではなく、エントリだけ残る可能性はある)

## copy (パーティションのコピー)

1 つのパーティションを、別の GPT ディスクの空き領域へ複製するコマンド (CLI のみ)。
コピーの仕組みは `ssdclone` と同じものを使う (NTFS は VSS スナップショットから使用中
クラスタだけを読み、それ以外は生コピー。コピーした範囲はすべて読み戻して照合する):

```
partmove copy <src-disk#> <part#> <dst-disk#> [--offset <o>] [--size <n>] [--letter <X>] [--no-vss] [--no-verify] [--strict-writers] [--apply] ...
```

- `create` と同じ置き方: `--offset` がなければ入る一番手前の空き領域を選ぶ。
  `--size` 省略時はコピー元と同じサイズ、コピー元より大きい `--size` を付けると
  パーティションが大きくなり、NTFS ならコピー後にファイルシステムも新しい
  サイズへ拡張する (`resize` と同じ `Resize-Partition`)。小さい `--size` は拒否
- 新しいパーティションは**新しい一意 GUID** を持つ (元の GUID は複製しない。別の
  ディスク上なので NTFS のボリュームシリアルは複製されるまま — Windows は別ディスク上の
  重複を許容する。`ssdclone` と同じ扱い)。タイプと属性はコピー元のまま。ドライブ文字は
  `--letter` を付けたときだけ割り当てる (付けなければ「文字を割り当てない」属性が立つ)
- 拒否する条件: コピー元が BitLocker (`-FVE-FS-`)、コピー元 = コピー先のディスク、
  コピー先がベーシック GPT 以外 (MBR・ダイナミック・Storage Spaces)、論理セクタサイズが
  違う両者、コピー先が起動中 Windows のディスク (`--allow-system-disk` で解除可能)
- クラッシュ安全性: **GPT エントリはデータのコピーと照合が終わってから書き込む**。
  途中で止まっても中途半端なパーティションは Windows から見えず、未割り当て領域に
  コピー途中のデータが残るだけなので、同じコマンドを再実行すればよい (ジャーナルは
  書かない。エントリを書いたあとに止まった場合は、コピー自体は完成している — 
  大きい `--size` の NTFS 拡張だけが未実行のことがあり、その場合はあとで
  `Resize-Partition` を実行すればよい)
- `--no-vss` / `--no-verify` / `--strict-writers` は `ssdclone` と同じ意味
  (ライブの NTFS をスナップショットなしで読む / 読み戻し照合をしない / 失敗した
  VSS ライターで中止する)

## backup / restore / image-info (イメージへのバックアップと復元)

1 つの NTFS パーティションの**使用中クラスタだけ**を独自形式のイメージファイルへ
保存し、あとで別の場所へ復元する。CLI では下の 3 コマンド、GUI ではパーティションの
操作メニューの「バックアップ…」(保存先・圧縮・増分ベースを選んで計画 → 確認 → 実行)
と左ナビの「イメージから復元」(イメージの内容表示と `--verify` 検証 → 新規作成か
既存パーティションへの上書きを選んで計画 → 確認 → 実行) が同じことを行う。
`--base` を付けると増分バックアップになる:

```
partmove backup <disk#> <part#> --to <image-file> [--compress] [--base <earlier-image>] [--apply] [--yes] ...
partmove restore <image-file> <disk#> [--part <n> | --new] [--size <bytes>] [--base <image>] [--apply] [--yes] ...
partmove image-info <image-file> [--verify] [--base <image>] [--json]
```

- **backup**: マウント中の NTFS は VSS スナップショットから (稼働中の C: も対象にできる)、
  マウントされていない NTFS は $Bitmap を直接読んで、使用中クラスタだけをイメージに
  入れる。ページファイル・休止ファイル・VSS 差分領域などスナップショットが止めない
  ものは ssdclone と同じく除外し、計画で件名を表示する
- イメージ形式 (バージョン 2): 128 バイトのヘッダ (マジック・バージョン・元のディスク/
  パーティション GUID・タイプ GUID・属性・パーティション長・セクタサイズ・NTFS
  ジオメトリ) + 128 バイトの第 2 ヘッダ (イメージ id・base の id と SHA-256 トレーラ・
  ブロックサイズ・ブロック数・base のファイル名・作成時刻) + base 名 +
  エクステント表 (使用中区間ごとのオフセット・長さ・格納長) + データ本体
  (`--compress` は 1 MiB 単位の deflate) + ブロックごとの使用中マップと SHA-256
  マップ + 末尾に全体の SHA-256。`<file>.tmp` に書いてから再読込して照合し、
  通ってから正式名に置き換える。第 1 段階のバージョン 1 イメージもそのまま読める
- **増分バックアップ**: `backup --base <既存イメージ>` は、使用中ブロック (クラスタ
  境界に揃った固定サイズ、通常 1 MiB) のうち内容が変わったものと新たに使用中に
  なったものだけを格納する。各イメージがブロックごとの SHA-256 マップを持つので、
  次の増分は base のデータを読まずにマップと比較できる (base は読み取りのみ、
  書き換えない)。使用中でなくなったブロックはマップで表す (復元では書かない)。
  base は同じパーティションのイメージでなければ拒否 (disk/partition GUID・
  パーティション長・セクタサイズ・NTFS ジオメトリが一致しないもの、出力先 =
  base 自身も拒否)。バージョン 1 の全量イメージを base にすることもできる
  (格納データを読んでマップを再計算する)
- 拒否する条件: NTFS 以外・BitLocker・MOVING・出力先が対象パーティション自身の上・
  出力先ボリュームの空きが見積もり不足・`--base` が別パーティションかジオメトリ違い
- **restore**: イメージの SHA-256 とエクステント表を先に全部検証し、壊れていれば対象に
  1 バイトも書かずに拒否。増分イメージを渡すとチェーンをたどる: 各イメージに記録
  された base のファイル名を同じフォルダで探す (先端だけ `--base` で明示指定も
  できる)。書き始める前にチェーン全体を検証し (各ファイルのトレーラ、id の連結、
  元パーティションの一致)、1 つでも欠落・破損・不一致なら何も書かずに拒否。
  各ブロックはチェーンで最も新しいイメージのものを使う。
  `--new` は空き領域に新しいパーティションとして復元する (copy と同じく「書いた
  データを読み戻して照合してから GPT エントリを公開」の順で、途中で止まっても
  中途半端なパーティションは見えない)。`--part <n>` は同じかそれより大きい既存
  パーティションへの上書きで、delete/format と同じ保護規則と確認がかかり、
  GPT エントリはそのまま (ボリュームをロック・マウント解除してから書く)
- `image-info`: ヘッダを表示する (`--json` で機械可読)。増分ではチェーン構成
  (各イメージの種類・時刻・ブロック数・サイズ) を古い順に表示する。
  `--verify` はテーブル・データ本体・SHA-256 トレーラを全部読み戻して照合する
  (読み取りのみ、ディスクは触らない)
- 復元されるパーティション GUID は既定で新規。`--keep-guids` はイメージの GUID を
  そのまま使うが、同じ GUID が接続中のディスクにあれば拒否
- `--size` で復元先をイメージより大きくできる (小さいのは拒否)。大きい復元先では NTFS を
  拡張する: `--new` はイメージの長さで公開してから `Resize-Partition`、`--part` は書き
  終えてボリュームが再マウントされてから `FSCTL_EXTEND_VOLUME` (diskpart の
  `extend filesystem` と同じもの) で拡張する

### schedule (スケジュール実行のバックアップ)

`backup` をタスクスケジューラに任せるコマンド群。定義は
`%ProgramData%\disk-manage\schedules\<name>.txt` (`kind=schedule` の機械用テキスト、
書き込みは `.tmp` + 確実な名前置き換え)、タスクは `\disk-manage\backup-<name>` として
登録され、SYSTEM 権限で `schedule run <name> --apply --yes` を実行する:

```
partmove schedule add <disk#> <part#> --dir <folder> --every daily|weekly:<mon,tue,...> --at HH:MM [--full-every N] [--keep-chains K] [--compress] [--name <id>] [--apply] [--yes] ...
partmove schedule list [--json]
partmove schedule remove <name> [--apply] [--yes]
partmove schedule run <name> [--apply] [--yes] [--log <file>]
```

- `--every daily` は毎日、`weekly:<mon,tue,...>` は指定曜日の週 1 回、`--at` はローカル
  時刻の HH:MM。`--full-every N` (既定 7) はチェーンが N 枚になったら次は全量、
  `--keep-chains K` (既定 2) は保持するチェーンの本数
- `schedule run` は全量か増分かを自分で決める: チェーンがない・長さが `--full-every`
  以上・リンク不整合やメンバー欠落・パーティションのジオメトリ変化があれば全量、
  それ以外はチェーン末尾を base にした増分。dry run では種別・base・出力ファイル名・
  保持による削除チェーンを表示する
- ソースはディスク番号ではなく **ディスク/パーティション GUID で解決**する
  (番号は抜き差しで変わる)。ちょうど 1 件に解決できなければ失敗する (取り外し・
  接続忘れ・同 GUID の複数ヒット)
- `add` は `backup` と同じ事前チェック (NTFS か・移動中でないか・BitLocker で
  ないか・保存先がソースのパーティション自身の上にないか) を行い、毎回の実行で
  失敗するような定義は登録しない。保存先の空き容量は実行のたびに確かめる
- `--dir` にまだ無いフォルダを渡すと、`add` が SYSTEM/Administrators 限定で作る
  (親フォルダは存在していること)。既存のフォルダは条件付きで使える (下の
  「セキュリティ」を参照)
- 保持は**チェーン単位**: 新しい全量が検証・公開されてからだけ行い、新しいものから
  `--keep-chains` 本 (今回の分を含む) を残して古いチェーンを丸ごと消す。消す順は
  チェーンの末尾から全量へ — 途中で止まっても残りは復元できる前方部分になる。
  削除は新しい全量のあとなので、保存先には一時的に**保持数 + 1 チェーン分**の
  空きが要る (`run` の容量見積もりは使用量ベース — マウント中の NTFS はライブの
  ビットマップと安定しないファイル、未マウントは raw $Bitmap)
- `--dir` の直下にある厳密な `<name>-YYYYMMDD-HHMMSS-full|incr.pmimg` で、
  ヘッダが定義のディスク/パーティション GUID と一致するものだけが対象。
  前方一致する別定義 (`data` に対する `data-nightly-*` など)・無関係な
  ファイル・壊れたイメージは**一切触れない**
- 前回の結果は `schedules\<name>.last.txt` に書く (状態・開始/終了・種別・ファイル・
  バイト数・削除したファイル・エラー)。`schedule list` がそれを表示し、
  `--json` では `last` オブジェクトとして出る。失敗は非 0 終了なので
  タスクスケジューラに結果が残る
- セキュリティ (SYSTEM で動くので必須、すべて fail closed):
  - `add` は `%ProgramData%\disk-manage`・`schedules`・`logs` の 3 つに保護 DACL
    を当てる — SYSTEM と Administrators だけがフルコントロール、継承しない。
    定義・タスク XML・last.txt・ロック・実行ログは作成の瞬間から
    「所有者 BUILTIN\Administrators + SYSTEM/Administrators 限定 DACL」の
    明示記述子付きで CREATE_NEW する (既存ファイルの DACL を引き継がない)。
    UAC オフや「オブジェクトの作成者」ポリシーのホストでは管理者が作った
    ファイルはユーザー SID の所有になるため、記述子を作る時点で付ける。
    `add` は既存の `logs\partmove.log` を同じ所有者/DACL に揃え直す
    (リパースポイントやハードリンク済みのものは拒否)
  - `run` は定義を開く**前に**信頼の連鎖を確かめる:
    `%ProgramData%\disk-manage` → `schedules` → `logs` → `partmove.log`
    → 定義ファイル、それぞれ「リパースポイントでない」+「所有者が SY か BA」
    +「他の SID に書き込み系権限を与える ACE がない (allow/deny 以外の
    ACE 型も拒否)」、ログはさらにハードリンクが自分だけ (リンク数 1)
    — 一般ユーザーが定義やログを書き換えられると、SYSTEM に任意の
    パーティションを読める場所へイメージさせられるため。last.txt は
    書く直前にもリパースポイントを再確認し、すり替えられていたら書かない。
    ファイル作成はすべて FILE_FLAG_OPEN_REPARSE_POINT 付きで、仕込まれた
    シンボリックリンクの先に SYSTEM がファイルを作ることもない
  - タスクが実行する exe は実行中の partmove.exe の正規化パスで、`%ProgramFiles%`
    (ProgramW6432) 配下でなければ `add` は拒否する — ユーザーが書き換えられる
    exe を SYSTEM で動かさないため
  - 予定実行のイメージには管理者専用の内容も入るので、作られた時点で
    SYSTEM/Administrators 限定 DACL を付ける (フォルダが読めても中身は
    読めない)。FAT/exFAT など ACL を持てないボリュームは `add` が警告し
    (ドライブを開ける人なら誰でもイメージを読み書き・削除できる)、
    `run` は DACL なしで続行する
  - 保存先フォルダもすり替えられてはいけない。`run` はそこへ SYSTEM で書き込み、
    古いチェーンを削除する。保存先かその上のフォルダ (ドライブ直下まで) の
    どれか 1 つでも一般ユーザーが名前を変えられると、ジャンクションに差し替えて、
    C: のイメージ (SAM ハイブを含む) を自分の USB メモリに書かせられる。
    既定の ACL では、ドライブ直下に作ったフォルダは Authenticated Users が変更
    できる。そこで:
    - `add` は、まだ無いフォルダなら作成時点で SYSTEM/Administrators 限定にする。
      既存のフォルダは、それと親フォルダを SYSTEM/Administrators だけが変更
      できる場合にだけ受け付ける。既存フォルダの DACL を書き換えることはしない
      (中身が誰のものか分からないため)
    - ジャンクションやマウントしたフォルダは保存先にも途中にも使えない
    - `run` は毎回この連鎖を、リンクをたどらずに開いたハンドル上で確かめ直す
    - 保存先にあるファイルは、所有者と DACL が予定実行のイメージと同じ条件を
      満たすものだけを候補にする。誰かが置いた有効なイメージを base にしたり、
      保持で消したりはしない
    - 保存先が add の確かめたボリュームのままかも毎回確かめる。リムーバブルの
      保存先が外れている間に、一般ユーザーが自分の USB メモリに同じドライブ文字を
      付けられるため (FAT なら ACL を確かめようがなく、NTFS なら add が作ったのと
      そっくりのフォルダを用意できる):
      - `add` は保存先のボリューム (`\\?\Volume{GUID}`) を定義に記録し、`run` は
        ドライブ文字がそのボリュームを指していなければ何も書かずに失敗する
      - ボリューム GUID は秘密ではない (`mountvol` で誰でも見られ、ボリュームを
        バイト単位で複製すれば同じ GUID になる)。そこで `add` は保存先に、
        SYSTEM/Administrators だけが読める 32 バイトの乱数の鍵ファイル
        (`<name>.dest-key`) を置き、定義にはその SHA-256 を記録する。`run` は
        鍵が一致するときだけ書く。この PC の管理者でなければ鍵を読めないので、
        細工した USB メモリには写せない
      - 確認してからイメージを書き始めるまでには、スナップショットの作成や
        増分のハッシュ計算で数分かかることがある。そこで `.tmp` を作った直後、
        1 バイトも書く前に、そのファイルのハンドルが指すボリューム・ドライブ文字・
        鍵をもう一度確かめる。それより後に差し替えると、開いているハンドルは
        外されたボリュームを指したままなので、書き込みは失敗するだけで、ほかの
        媒体には移らない
      - 保存先のディスクを入れ替えたら、`schedule remove` してから `add` し直す
      - リムーバブルの保存先は、媒体そのものを管理できることが前提。媒体を
        持ち出せる人は、別の PC でイメージも鍵も読める (ACL はその PC の上で
        しか効かない)
- `schedule remove` はタスクと定義だけを消す。イメージファイルは決して消さない
  (保存先の鍵ファイルも残る。同じ名前で `add` し直すと置き換わる)
- GUI では、左ナビの「予約バックアップ」で一覧・今すぐ実行・削除、
  パーティションの操作バーの「予約…」で登録ができる (確認は GUI 側で行い、
  `--apply` は `--yes` つきで実行される。実行前チェック・保存先の信頼チェーンは
  CLI と同じものがそのまま効く)

## split / merge (パーティションの分割・結合)

NTFS のデータ パーティションを、**フォルダ単位で**分ける・1 つにまとめるコマンド (CLI のみ)。
どちらも Windows を起動したまま行い、ファイルは 1 つずつ「コピー → 読み戻して SHA-256 照合 →
正式名に変更 → 元を削除」の順で移す:

```
partmove split <disk#> <part#> --dir <folder> [--dir <folder>]... [--label <L>] [--letter <X> | --no-letter] [--apply] ...
partmove merge <disk#> <A#> <B#> [--apply] ...
```

- **split**: パーティションの後ろ側を縮小して新しいパーティションを作り、`--dir` のフォルダを
  そこへ移す (`D:\Photos` のようなドライブ文字付きか、ルートからの相対パス `Photos`)。
  新しいパーティションの大きさは、移すファイルの実容量 (クラスタ切り上げ + MFT 見込み + 64 MiB)
  に 10% (最低 1 GiB) の余裕を足したもの。ラベルの既定は最初のフォルダ名、ドライブ文字の既定は
  空いている最初の文字 (D: 以降)
- **merge**: B (A のすぐ後ろ、間に空き領域だけ) のファイルを `A:\_merged_<B のラベル>` へ移し、
  B を削除して A を B の終わりまで広げる (A に同名があれば `_2`, `_3`…)。B には `delete` と
  同じ保護 (起動中の Windows・ESP・ページファイル・BitLocker など) がかかる。A は C: でもよい
- ジャンクション・シンボリックリンクはリンクのまま移す (リンク先はたどらない)。代替データ
  ストリーム・ACL・属性・タイムスタンプ・圧縮もいっしょに移る
- 拒否する条件: 移すファイルが使用中 (一覧を表示するので閉じてから再実行)、EFS 暗号化・
  ハードリンク・クラウドのプレースホルダーなど未対応のファイル、NTFS 以外、起動中の
  Windows のパーティションの分割、A の空きが B のファイルに足りない、新しい分の縮小ができない
  (Windows の縮小下限)
- クラッシュ安全性: 手順 (縮小・作成・フォルダごとの移動・削除・拡張) は 1 本のジャーナルに
  記録し、`partmove resume` で続きから再開する。ファイルはどの時点で止まっても **少なくとも
  一方に完全な形で残る** (コピー途中のものは `.dm-partial` という名前で、照合が通るまで正式名に
  ならない。元を消すのは照合後)。再開すると、同じ名前が両方にあるファイルは中身を比べて、
  一致すれば元を消す (違えば何も消さずに止まる)。移動の途中で止まった間はフォルダが両方に分かれて見える

### `merge --preos`: 使用中のファイルがある B を起動時に結合する

```
partmove merge <disk#> <A#> <B#> --preos [--apply] [--yes]
```

B のファイルがアプリやサービスに開かれていて移せないとき、結合を次の再起動時の PreOS
(起動時実行) に予約します。予約・確認・取り消しは `move --preos` と同じです
(`preos --status` / `--cancel` / `--rearm`)。

- 予約時: 走査で「使用中」だけだったファイルは警告として一覧に出して通します。EFS・
  ハードリンク・未対応のリパースポイントなどは今までどおり拒否します。休止状態の確認も
  `move --preos` と同じです
- PreOS で: キューは「ファイル移動 → B の削除 → A の拡張」の 3 ステップです
  - ファイル移動の前に B をもう一度走査し、移せないファイルが 1 つでもあるか、A の空きが
    足りなければ、1 ファイルも動かさずに失敗します (予約後にファイルが増えた場合など)
  - 移し方はオンラインと同じ (1 ファイルずつ コピー → SHA-256 照合 → 正式名 → 元を削除)。
    途中で電源が切れても次の PreOS 起動で続きから移します
  - B の削除は、B に `System Volume Information` / `$RECYCLE.BIN` 以外が残っていれば拒否します。
    削除の記録前に止まっても、B が消えていて範囲に別のパーティションが無ければ完了とみなします
  - A の拡張は `allocate --preos` と同じ (GPT の長さを書き換えてから `FSCTL_EXTEND_VOLUME`)
- 制限: 予約から再起動までの間に、A に同じ名前の `_merged_…` フォルダを作らないでください
  (中身が混ざります)

### `split --preos`: 使用中のフォルダ・C: のフォルダを起動時に分ける

```
partmove split <disk#> <part#> --dir <folder> [--dir <folder>]... [--label <L>] [--letter <X> | --no-letter] --preos [--apply] [--yes]
```

移すフォルダに使用中のファイルがあるとき、または起動中の Windows (C:) の
フォルダを分けたいときに、分割を次の再起動時の PreOS に予約します。確認・
取り消しは `move --preos` と同じです。

- 予約時: ホストがオンラインのまま P の縮小・Q の作成 (フォーマット・ドライブ
  文字の割り当て) まで行い、キュー (縮小と作成は完了済み、ファイル移動だけが
  未実行) を書いて次の起動を予約します。「使用中」だけだったファイルは
  `merge --preos` と同じく警告として一覧に出して通し、休止状態の確認も同じです。
  予約はいつもの split のジャーナルで記録されるので、途中で止まっても
  `partmove resume` で続きからやり直せます (キューは 2 重に作られません)
- C: のフォルダも `--dir` に指定できますが、Windows が起動・維持に必要とする
  フォルダ (Windows、Program Files、ProgramData、Recovery、Users 直下、各
  プロファイルのルートと AppData、既知のフォルダのルートなど) は拒否します。
  ユーザーの自分のフォルダや既知のフォルダの中のフォルダは移せます
- PreOS で: キューはファイル移動だけを実行します。移動の前にフォルダを
  もう一度走査し、移せないファイルが 1 つでもあるか移動先の空きが足りなければ、
  1 ファイルも動かさずに失敗します (予約後にファイルが増えた場合など)
- 制限: 予約から再起動までの間に、Q (ドライブ文字付きで見えています) に
  同じ名前のフォルダを作らないでください (中身が混ざります)

## recluster (NTFS のクラスタサイズ変更)

NTFS パーティションのクラスタサイズを、中身を失わずに変えるコマンド (CLI のみ):

```
partmove recluster <disk#> <part#> --cluster <bytes> --stage <X:\dir> [--apply] [--yes] ...
```

`--cluster` は 512 B から 64 KiB までの 2 の冪 (例 `4096`, `65536`)。手順は 3 工程:

1. **stage**: ボリュームの全ファイルを `--stage` (別の NTFS ボリューム上のフォルダ) へ移す
   (split/merge と同じ「コピー → SHA-256 照合 → 正式名 → 元を削除」の順で 1 ファイルずつ)
2. **format**: ボリュームを指定クラスタサイズでクイックフォーマット。GPT エントリ・ボリューム
   ラベル・ドライブ文字はそのまま
3. **restore**: 退避フォルダの中身を戻し、空になった退避フォルダを消す

- `--stage` は**別のボリューム**の NTFS 上にあること (代替データストリーム・ACL・ジャンクションを
  保持するため)。空きは移すファイルの実容量 (クラスタ切り上げ + MFT 見込み) 以上必要。
  ボリュームのルートそのものは指定できない
- フォーマットの直前に退避フォルダのファイル数・バイト数をジャーナルの記録と再照合し、合わ
  なければフォーマットしない。退避が消えるのは戻しきったあとだけなので、どこで止まっても
  全ファイルがどちらか一方に完全な形で残る
- 途中でクラッシュしたら `partmove resume --apply` で続きから再開 (ジャーナルは `kind=recluster`)
- 拒否する条件: NTFS 以外・ボリュームなし、今と同じクラスタサイズ、不正なサイズ、`--stage` が
  対象自身のボリューム上・NTFS 以外・空き不足・ドライブルート、使用中ファイル・EFS・ハード
  リンク・未対応のリパースポイント (split/merge の走査と同じ)、起動中 Windows のパーティション・
  ESP・MSR・回復・ページファイル・BitLocker (保護マトリクスは delete/format と同じ、
  `--force-system` で緩和できるものは同様に緩和)
- ジャーナルファイルは対象パーティション内にも退避フォルダ内にも置けない (フォーマット・
  削除で失われるため拒否)

## ドライブ文字・ラベル・タイプ・属性 (letter / label / set-type / set-attr / align-check)

パーティションの「中身」ではなく「まわりの情報」を変える小さな書き込みコマンド群。letter /
label / align-check は GPT ディスク限定 (MBR は move と同じく拒否)、`set-type` と
`set-attr --active` は MBR ディスクにも対応する。dry run → `--apply` (確認 + 実行ログ)
の流れは move と同じ。

```
partmove letter <disk#> <partition#> (--set X | --remove)
partmove label <disk#> <partition#> <label>
partmove set-type <disk#> <partition#> --type <data|recovery|esp|msr|GUID|0xHH>
partmove set-attr <disk#> <partition#> [--hidden on|off] [--read-only on|off] [--no-automount on|off] [--active on|off]
partmove align-check <disk#>
```

- `letter`: `SetVolumeMountPointW` / `DeleteVolumeMountPointW` でドライブ文字を付け替える・外す。
  `--set X` は X をそのボリューム唯一の文字にする (ボリュームに付けられる文字は 1 つだけなので、先に今の文字を外してから X を付ける。X が付かなければ元の文字に戻す)。
  `--remove` は全ての文字を外す。**起動中の Windows のドライブ文字
  (C: など) と、ページファイルがあるドライブの文字は `--set` の付け替えでも `--remove` でも外せない**
- `label`: `SetVolumeLabelW` でボリュームラベルを変更 (空文字で消去)。NTFS は 32 文字、
  FAT 系は 11 文字まで (DOS 予約文字・非 ASCII 不可)。その FS のルールを超えるラベルは拒否
- `set-type`: GPT ディスクではパーティションタイプ GUID を 1 回のレイアウト書き込みで変更
  (move が使うのと同じ書き込み経路で、書き戻し確認つき)。名前 `data`/`recovery`/`esp`/`msr`
  か任意の GUID。移動中パーティションの専用 GUID (`MOVING`) には変更できない。**ESP / MSR /
  システムディスクの回復パーティションは `--force-system` が要り、起動中の Windows 自身の
  パーティションは `--force-system` でも変更しない**。
  MBR ディスクではタイプバイトを書き換える (プライマリは LBA 0、論理はその EBR の 1 セクタ
  書き込み): `0x07` (NTFS/exFAT)、`0x0B`/`0x0C` (FAT32)、`0x06`/`0x0E` (FAT16)、`0x83`
  (Linux) などの 16 進 1 バイトか、別名 `data` (0x07) / `recovery` (0x27) / `esp` (0xEF)。
  空き (0x00)・拡張 (0x05/0x0F/0x85)・ダイナミック (0x42) のタイプ、拡張コンテナ自身の
  タイプ変更 (EBR チェーンが壊れる)、保護 MBR や壊れたシグネチャは拒否
- `set-attr`: GPT 属性ビットの変更 — `--hidden` (bit 62, エクスプローラーに出さない)、
  `--read-only` (bit 60, ボリュームを読み取り専用にする)、`--no-automount` (bit 63, ドライブ文字を
  自動で付けない)。複数フラグ可。関係ないビットはそのまま残るので、回復パーティションの
  `0x8000000000000001` は壊れない。保護ルールは set-type と同じ。
  MBR ディスクでは `--active on|off` だけが使える (GPT ビットは MBR では拒否、GPT での
  `--active` も拒否)。`--active on` は BIOS の決まりどおり同じディスクの他のプライマリの
  アクティブフラグを外すことを計画に明示し、LBA 0 を 1 回だけ書き込む。論理パーティションと
  拡張コンテナには付けられず、**Windows の入っているディスクでは `--allow-system-disk`
  でも拒否** (アクティブの付け間違いは起動不能にする)。MBR のどちらのコマンドも、書く前後で
  ディスクシグネチャ・全パーティションの位置と長さ・EBR チェーンが変わっていないことを照合し、
  書き込み後にセクタを読み戻して一致を確認する
- `align-check`: 各パーティションの開始位置が 1 MiB (と 4 KiB) 境界からどれだけずれているかを
  表示する読み取り専用コマンド。ずれていれば、ずれのぶんだけスライドして直す `partmove move`
  コマンドを隣の空きが許す範囲で提示する (自動では動かさない)
- `list` の表示も充実させた: ドライブ文字・ファイルシステム・ラベル・使用/空き容量・属性名
  (例 `attrs:required,no_automount`)・BitLocker を、Windows が答えられる範囲で併記する
## resize (パーティションの縮小・拡張)

1 つの NTFS パーティションをその場で縮小・拡張するコマンド (CLI のみ)。ファイルシステムと
GPT エントリは Windows の `Resize-Partition` が一緒に変える (`allocate` の縮小・拡張
ステップと同じ仕組み):

```
partmove resize <disk#> <part#> (--size <n> | --by <+n|-n>) [--force-system] [--apply] ...
```

- `--size` は変更後のサイズ、`--by` は増減 (`+` で拡張、`-` で縮小)。サイズは必ず 1 MiB 単位
- 縮小: `Get-PartitionSupportedSize` が答える下限 (移動できないファイルによる) より
  小さくは拒否する。要求がそのオンライン下限を下回るときは、`allocate` と同じ診断で
  移動できないもの (ページファイル・hiberfil.sys・復元ポイントの記憶域) とサイズを
  一覧し、取り除く対処 (上記 `partmove hibernate --off` / `partmove shadows --delete` /
  `pagefile --off` + 再起動) を案内する。対処後に再実行すれば下限を測り直せる
- 拡張: パーティションの直後にある空き領域にしか広げない。直後が別のパーティションの
  ときは拒否し、`partmove allocate` (後ろのパーティションから容量を移す) を案内する。
  ファイルシステムは新しいパーティションサイズいっぱいまで広がる
- dry run には現在のサイズ・下限・上限 (直後の空き) と計画を表示する。`--apply` は
  他と同じシリアル確認 + 実行ログ
- 対象は NTFS ボリュームを持つパーティション (ベーシック・回復タイプ)。ただし回復パーティションは
  Windows (`Get-PartitionSupportedSize`) が縮小も拡張も許さないため、実際には拒否される。ESP/MSR や
  他のファイルシステムは拒否。BitLocker のボリュームはロックを解除してあれば暗号化したまま縮小・拡張する
  (ロック中・暗号化/解除の途中は拒否。`--force-system` で警告に下げられる)。
  稼働中の Windows のパーティション (C:) も、`--allow-system-disk` 付きで Windows が
  許す範囲ならオンラインのまま縮小・拡張できる (C: の拡張は `allocate` や
  `ssdclone --grow-c` のあとの仕上げとしてそのまま使える)
- 縮小対象のボリュームに別の Windows の休止イメージがあるときも拒否する (縮小は
  ファイルシステムのデータを動かすので、休止中の Windows が再開すると壊れる)
- 「Y から容量を取って X を広げる」は `resize` ではなく `allocate` を使う
- 1 回の `Resize-Partition` で終わるのでジャーナルは書かない。`--apply` のあとで
  GPT の長さを読み戻して確かめる
## convert (MBR ⇔ GPT 変換)

データディスクのパーティション形式を、中身を消さずに MBR ⇔ GPT で切り替える
(CLI のみ)。`diskpart` の `convert gpt`/`convert mbr` は空のディスクしか受け付けず、
`mbr2gpt` はシステムディスク向けで条件が厳しいため、これらに当てはまらない
データディスクを対象にする:

```
partmove convert <disk#> --to gpt|mbr [--allow-system-disk] [--apply] [--yes] [--log <file>] [--json]
```

- すべてのパーティションの位置・長さ・内容はバイト単位でそのまま。書き換えるのは
  パーティションテーブルの領域だけ
- **MBR → GPT**: 基本パーティションに加えて、拡張パーティション内の論理パーティション
  (EBR チェーン) も読み、同じ位置のまま並列の GPT エントリにする (拡張の殻は消える)。
  タイプバイトの対応: `0x07` (NTFS/exFAT)、`0x0B`/`0x0C` (FAT32) → 基本データ、
  `0x27` → 回復、`0xEF` → ESP。それ以外のタイプはバイトを示して拒否。
  GPT は先頭 34 セクタ (4Kn では 6) と末尾 33 セクタ (同 5) を使うため、そこに重なる
  パーティションや EBR のあるディスクは拒否する。その場合先に `partmove move` で
  ずらせば変換できる (必要な距離とコマンドを表示。こちらからは自動で動かさない)
- **GPT → MBR**: パーティションは 4 個まで (論理パーティションの合成はしない)。
  終端が MBR の限界 (2^32 − 1 セクタ ≒ 512 B で 2 TiB) を超えるもの、MBR のタイプに
  対応しない GPT タイプのものは拒否。MSR は中身がファイルシステムでないときだけ
  「削除する」と計画に明記して落とす (MBR に MSR は存在しない)
- **通常はデータディスクが対象**。MBR のアクティブ (起動) フラグ付きパーティションや
  使用中の ESP を含むディスクは拒否する (下記のシステムディスク経路を参照)
- **システムディスクの MBR → GPT 変換** (`--allow-system-disk` 付き、CLI のみ、実験的)。
  変換そのものは Windows 標準の `%windir%\System32\mbr2gpt.exe` に任せ、partmove は
  事前チェック・確認・実行ログ・事後検証と次の手順の案内を担当する (下記
  「システムディスクの UEFI 化」参照)。GPT → MBR 方向は Windows 11 が UEFI 前提で
  BIOS 用ブートコードを書く標準手段がないため拒否する
- 書き込み順はクラッシュ安全: MBR → GPT は末尾のバックアップ GPT → 先頭の GPT →
  最後に LBA 0 を保護 MBR に書き換え、GPT → MBR は逆にまず LBA 0 に本物の MBR を書いてから
  GPT の名残を消す。どの 1 セクタの書き込みの途中で落ちても、ディスクは必ずどちらかの
  形式として読める。ジャーナルはなく、止まったら**同じ `partmove convert` をもう一度
  実行すれば続きが完了する** (ディスク自身が記録になっている)
- 変換後は `IOCTL_DISK_UPDATE_PROPERTIES` で Windows に再読み込みさせ、形式・各
  パーティションの位置・タイプが計画どおりか照合してから完了とする
- ボリューム ID が変わるためドライブ文字は変わることがある。BitLocker ボリュームの
  内容はそのまま引き継がれるが、計画時に警告を出す

### システムディスクの UEFI 化 (MBR → GPT)

稼働中の Windows が載っているディスクを MBR から GPT に変換し、UEFI 起動に切り替えられる
ようにする (CLI のみ・実験的)。変換そのものは Windows 標準の
`%windir%\System32\mbr2gpt.exe` に任せ、partmove は事前チェック・確認・実行ログ・
事後検証と次の手順の案内だけを受け持つ:

```
partmove convert <disk#> --to gpt --allow-system-disk [--apply] [--yes] [--log <file>] [--json]
```

- 対象は**稼働中の Windows が載っている MBR ディスクのみ**。
  `--allow-system-disk` をデータディスクに付けても拒否する。`--to mbr` は常に拒否
  (Windows 11 は UEFI/GPT 前提で、BIOS 用ブートコードを書く標準手段がないため)。
  すでに GPT なら「変換の必要なし」で終わる
- 事前チェック (自前の MBR 解析 + ホスト情報、不明ならすべて失敗扱い):
  基本パーティション 3 個以下・拡張/論理なし・アクティブがちょうど 1 個・
  GPT 領域 (先頭 34 / 末尾 33 セクタ) が空いている・型バイトが Windows の対応表にある
  (0x07/0x0B/0x0C → 基本データ、0x27 → 回復)、実行中のファームウェアが BIOS、
  OS パーティションが ESP 用に縮小可能 (512e なら 100 MiB、4Kn なら 260 MiB + 余裕)、
  BCD の既定エントリが実行中の Windows を指す、BitLocker が解除済みか保護中断中
  (保護が有効なボリューム・暗号化途中・ロック中は拒否。中断の仕方
  `Suspend-BitLocker -RebootCount 0` を案内)、PreOS 予約がない、
  `mbr2gpt.exe` が存在する。高速スタートアップ有効時とファームウェア切替の必要は警告
- **dry run でも** `mbr2gpt /validate /disk:N /allowFullOS /logs:<一時フォルダ>` を実行し、
  戻り値とログ末尾をチェックに載せる (validate は書き込まない)
- `--apply` はいつもの確認ゲート (対象の識別 + 確認、計画行に「以後 UEFI 起動のみ」と明記)
  + 実行ログ。`mbr2gpt /convert` を動かし、終了コード
  (0 成功 / … / 100 = GPT 化成功だが BCD の一部未復元) と出力を記録する
- 成功後は `IOCTL_DISK_UPDATE_PROPERTIES` で読み直して検証: GPT になったこと、
  各パーティションの開始位置が不変、OS パーティションのみ ESP 分縮小、
  ESP がちょうど 1 つ増えて旧 OS 範囲内・他と重ならない、0x27 が回復型+属性を保持、
  旧システムパーティションが基本データになることを確認する
- 終了コードが失敗でもレイアウトを読み直し、「まだ MBR (BIOS 起動はそのまま)」か
  「GPT になった」かの実状態とログの場所を表示する
- 成功後の案内: 完全シャットダウン (`shutdown /r /t 0`、高速スタートアップ有効時は
  `powercfg /h off` のあと `shutdown /s /t 0`) → ファームウェアを UEFI 起動に切替 →
  BitLocker を中断していたら保護機能の削除・再作成して再開。旧システムパーティション
  (基本データになり、UEFI での初回起動後にドライブ文字が付くことがある) の
  文字は `partmove letter <disk> <part#> --remove --apply --allow-system-disk` で外せる
  (番号は変換後の GPT での番号で、案内にはその番号で表示する)。**ファームウェアや
  BCD・レジストリの設定をこちらから自動で変えることはない**

## wipe / recover (消去・削除パーティションの復旧)

パーティションやディスク全体をゼロで埋めてデータを消す `wipe` と、削除した
パーティションを空き領域の中から見つけて GPT エントリを書き戻す `recover`
(CLI のみ):

```
partmove wipe <disk#> [<part#>] [--trim] [--verify] [--force-system] [--apply] ...
partmove recover <disk#> [--deep] [--apply --pick <n>] ...
```

- `wipe`: パーティション番号を付けるとそのパーティションのバイト範囲だけをゼロで
  埋める (GPT エントリは残る)。省略するとディスク全域 — パーティションテーブル
  ごと消える。`--apply` は他と同じシリアル確認 + 実行ログ
- 拒否ルールはパーティション消去も `delete`/`format` と同じ (ESP・MSR・回復・
  BitLocker は `--force-system` で解除。動作中の Windows のパーティションとその
  ESP はフラグを付けても触らない)。**ディスク全体の消去は、動作中の Windows が
  あるディスクではどのフラグを付けても拒否** — OS ごと消える操作なので
  `--allow-system-disk` も `--force-system` も効かない
- どちらの消去でも、範囲に重なるボリュームは先にロックして dismount したまま最後
  まで保持する (使用中でロックできないボリューム — ページファイルがあるボリューム
  など — があれば書き込む前に拒否)
- `--verify`: 消した範囲を全セクタ読み戻して 0 であることを確認する
- `--trim`: ゼロ埋めのあと、デバイスが `StorageDeviceTrimProperty` で TRIM 対応を
  答えたときだけ DSM TRIM (`IOCTL_STORAGE_MANAGE_DATA_SET_ATTRIBUTES` の
  `DeviceDsmAction_Trim`) を範囲に発行する。非対応や失敗は表示するだけで、消去
  自体は成功とする (ゼロ埋めが本体)
- 途中で落ちてもパーティションテーブルは壊れない: パーティション消去は自分の範囲
  しか書かず、ディスク全体消去は先頭から順に書くのでテーブルは真っ先に消える。
  ジャーナルは書かない (冪等なので再実行すればよい)
- `recover`: 削除したパーティションを探す読み取り専用スキャン (既存パーティション
  の内側は絶対に読まない)。NTFS (末尾のバックアップブートセクタから見つけるもの
  含む)・FAT32・exFAT のブートセクタを、まず 1 MiB 境界だけ探し、`--deep` で
  空き領域の全セクタを調べる。BPB の照合、NTFS のバックアップブートセクタ一致と
  $MFT/$MFTMirr のレコード署名まで確認した候補を `high`、そうでないものを `low`
  の信頼度で、読めたラベル・位置・サイズとともに表示する
- `recover --apply --pick <n>`: 選んだ候補を GPT のベーシックデータパーティション
  として (新しい一意 GUID で) 書き戻す。既存パーティションと重なる候補は必ず拒否。
  `--apply` がなければ何も書かない
- ATA Secure Erase / NVMe Format による消去は**実装していない**: USB ブリッジ経由
  ではたいてい届かず (ブリッジが ATA/NVMe のパススルーを通さないか握り潰す)、
  デバイスが frozen state のときコマンド自体を拒否され、誤ればドライブを文鎮化
  しかねない。全セクタを確実に上書きできるゼロ埋め + TRIM がこのツールの安全側
  の選択 (Secure Erase は SECURITY SEND/RECEIVE 系の
  `IOCTL_ATA_PASS_THROUGH`、NVMe Format は `IOCTL_STORAGE_PROTOCOL_COMMAND`
  経由になる)

## check (ファイルシステムの検査・修復・サーフェステスト)

パーティションのボリュームに対して chkdsk を実行する `check` (CLI のみ):

```
partmove check <disk#> <part#> [--surface] [--repair] [--allow-system-disk] [--apply] [--yes] [--json] [--log <file>]
```

- 既定は**読み取り専用**: `chkdsk <ボリューム>` を `/f` なしで実行し、終了コード
  (0=問題なし・1=修復済み・2=クリーンアップ要・3=エラー/検査不能) と出力の
  要約をテキストまたは `--json` で返す。プロセスの終了コードも同じ値
- ボリュームがマウントされていない (ドライブ文字が無い)、NTFS 以外、BitLocker
  がロック中または変換中、起動中の Windows のパーティションなどは、理由と
  対処つきのチェック (Fail/Warn) として返し、chkdsk は実行しない。
  ドライブ文字の無い NTFS は chkdsk が開けないため拒否 (先に `partmove letter`
  で文字を割り当てる)
- `--surface`: パーティションの全範囲を 1 MiB 単位で**読み取りだけ**して、
  読めなかった範囲をオフセット/長さで一覧する (進捗は `--json` の `progress`
  イベント `phase:"surface"`)。書き込み・ボリューム操作は一切しないので
  NTFS 以外でも実行でき、読み取りはディスクの raw 読み取りをそのまま使う
- `--repair`: `chkdsk /f /x` を実行する (ボリュームをロックして dismount する
  ので起動中の Windows のパーティションでは必ず拒否)。`--apply --yes` が両方
  必要で、`--apply` なしなら修復計画の dry run。実行ログにも記録される
- `--allow-system-disk`: `--repair --apply` を起動中の Windows がある
  ディスクに対して許す (既定ではシステムディスクへの apply を拒否。
  読み取り専用の検査・`--surface` はシステムディスクでもできる)

## ntfs-map (NTFS 全体のマップと整合性の確認)

`ntfs-map` は、パーティションの NTFS をディスクの生セクタから丸ごと読みます。
使用中の MFT レコードと属性のラン (どのクラスタに何があるか) をすべて一覧にし、
`$Bitmap` との整合とボリュームの状態を確認します。CLI のみの読み取り専用で、
issue #13 のオフライン縮小の土台です。

```
partmove ntfs-map <disk#> <part#> [--json]
```

- 読んでいる間は、メタデータが変わらないようボリュームをロックしてマウントを
  解除します。開いているファイルがあってロックできなければ、何もせずに失敗
  します。終わったあとは、次のアクセスで Windows が再マウントします
- 整合として確かめること:
  - 2 つの属性が同じクラスタを使っていない
  - `$Bitmap` の使用中ビットが属性のランと過不足なく一致する
  - `$MFT:$BITMAP` がレコードの使用中フラグと一致する
  - 各属性のセグメントが VCN を隙間なく覆い、サイズが合う
  - 属性リストと拡張レコードが互いを指している
- 状態として確かめること (どれか 1 つでも満たさなければオフライン縮小はできない):
  - `$Volume` に保留中の処理 (dirty など) がない
  - `$LogFile` が正常に閉じられている
  - `hiberfil.sys` に休止イメージがない
- 終了コード:

  | コード | 意味 | 対処 |
  |---|---|---|
  | 0 | 整合していて、ボリュームも静止している | — |
  | 2 | 整合しているが、静止していない | `chkdsk`、一度マウントして外す、休止から復帰して完全シャットダウン |
  | 3 | 不整合がある | — |
  | 1 | 理解できない構造があった (推測では先へ進まない) | — |
- 次のパーティションは拒否します:
  - 起動中の Windows のパーティション (ロックできないため)
  - BitLocker (生セクタは暗号文のため)
  - NTFS 以外

## ntfs-shrink (オフライン NTFS 縮小、実験的)

`ntfs-shrink` は、パーティションとその NTFS を `--size` までオフラインで縮めます。
新しい末尾より後ろの使用中クラスタを、すべて手前の空きへ動かします。Windows の
縮小が動かせないファイル ($LogFile、ページファイルなど) も対象です。CLI のみで、
issue #13 の段階 B です。

```
partmove ntfs-shrink <disk#> <part#> --size <n> [--journal <file>] [--apply] [--yes] [--log <file>]
partmove resume [--journal <file>] [--apply] [--yes]     # 中断した縮小の再開
```

- 実行中はずっと、ボリュームをロックしてマウントを解除します。開いているファイルが
  あってロックできなければ、何も書かずに失敗します
- 始める前に `ntfs-map` と同じ走査をして、整合していて静止していることを確かめます
  (上の表の 0 でなければ拒否)
- 途中で電源が切れても大丈夫な順序で書きます:
  - 最初にパーティションの種類を MOVING にし、両方のブート セクタを隠します
  - extent ごとに、データをコピーしてから、レコードのイメージをジャーナルに書いて
    (WAL) レコードを書き、最後に `$Bitmap` を更新します
  - 仕上げでは `$Bitmap` と `$BadClus` を切り詰め、ブート セクタの大きさを書き換え、
    新しい大きさでボリューム全体を検査します。それからブート セクタを戻し、GPT の
    長さと種類を一度に書きます
  - 中断したら `resume` で続きから実行します (ディスクは GUID で探します)
- ジャーナル (`--journal`、既定 `partmove.journal`) と計画ファイル
  (`<journal>.plan`) は、縮めるボリューム以外に置きます。同じボリュームなら拒否します
- 次の場合は拒否します:
  - シャドウ コピーがある (このボリュームのもの、またはここに差分領域があるもの)。
    クラスタを動かすと壊れるためです。`partmove shadows --delete` で消してから
    実行してください
  - 起動中の Windows のパーティション、BitLocker、NTFS 以外
  - `--size` がクラスタ サイズの倍数でない、またはいまより小さくない
  - v1 で扱えない形:
    - `$MFT` 自身のデータを動かす必要がある
    - 詰まったレコードのランリストを伸ばす必要がある (属性リストの拡張は v1 の範囲外)
- VHDX (512 B / 4Kn) で検証した内容:
  - 2 回の強制中断から `resume` で完了する
  - 続けてもう一度縮める
  - Windows の拡張で元の大きさに戻す
  - 各段階で `chkdsk` と `ntfs-map` がクリーンで、全ファイルのハッシュが一致する

### `--preos`: C: を起動時に縮める

```
partmove ntfs-shrink <disk#> <part#> --size <n> --preos [--allow-system-disk] [--apply] [--yes]
```

C: は Windows が動いている間はロックできないので、`--preos` で次の再起動時の
PreOS (起動時実行) に縮小を予約します。予約と実行の流れは `move --preos` と同じです
(`preos --status` / `--cancel` / `--rearm`、C: の間は既定の起動先を固定)。

- 予約時 (ホスト):
  - `ntfs-shrink` と同じ拒否 (BitLocker、NTFS 以外、シャドウ コピー) に加え、
    休止状態の確認をします
  - 稼働中のボリュームを読んで見積もります。`$MFT` が邪魔になるなど計画が立たない
    ときは拒否します。読み取りが揺れて見積もれないときは警告だけです
  - **予約済み記憶域**: Windows は C: に数 GB の予約済み記憶域を持ち、NTFS はその分を
    ほかのファイルに使わせません。縮小後の空きが「NTFS の予約分 + 256 MiB」を下回るサイズは
    拒否します (256 MiB は Windows の入ったボリュームのときだけ) (縮めすぎると使える空きが 0 になり、Windows が一切書き込めなくなります。
    VMware の検証で、この確認がない版は Windows Search などが起動に失敗しました)。
    もっと縮めたいときは先に `DISM /Online /Set-ReservedStorageState /State:Disabled`
    で予約済み記憶域を無効にします (VMware の検証では、無効にして Windows の最小サイズより
    4 GiB 小さく縮め、384 MiB のデータを移動して起動・ファイル・スキャンとも問題なし)。
    Windows の入っていないボリュームは NTFS の予約分 (数 MiB) だけを残して縮められます
- PreOS で:
  - 予約済みクラスタ数をマウント中のボリュームから読み直し (読めなければ拒否)、
    ボリュームをロックし、静止したボリュームを走査してから計画します。計画が
    立たなければ何も書かずに失敗します
  - 予約後にできたシャドウ コピー (`System Volume Information` の VSS ストア
    ファイル) があれば拒否します。PreOS には VSS サービスがないためです
  - 縮小のジャーナル (`shrink.txt`、計画は `shrink.txt.plan`) はキューの隣に置きます。
    電源が切れても次の PreOS 起動で続きから実行します。縮小の途中では `--cancel` を
    拒否します
- 制限: 別のボリュームに差分領域を置いた C: のスナップショットが、予約後に
  作られた場合は PreOS からは見えません。予約から再起動までの間は
  システムの復元ポイントを作らないでください

## fsconvert (ファイルシステム変換: FAT/FAT32 ↔ NTFS)

`fsconvert` は 2 方向の変換を持つ (CLI のみ、issue #82):

```
partmove fsconvert <disk#> <part#> --to ntfs  [--force-system] [--apply] [--yes] ...
partmove fsconvert <disk#> <part#> --to fat32 --stage <X:\dir> [--accept-loss] [--apply] [--yes] ...
```

### FAT/FAT32 → NTFS (`--to ntfs`)

- Windows 標準の `convert <文字>: /fs:ntfs /x` を実行する
  (ドライブ文字が必要、`/x` がボリュームを強制 dismount)
- **不可逆**: NTFS から FAT32 へは戻せない (確認でも明示する)
- dry run が既定で、`--apply` は他と同じシリアル確認 + 実行ログ
- 拒否ルール: 変換元が FAT/FAT32 以外 (NTFS は「変換不要」、exFAT 等は「未対応」)、
  ドライブ文字なし (`partmove letter` を案内)、起動中 Windows のパーティション・
  ESP・MSR・回復・BitLocker・ページファイル (delete/format と同じ保護マトリクス、
  `--force-system` で解除できるものは同じ)、NTFS メタデータ分の空き容量不足
  (使用量の約 1%、最低 50 MiB を目安)。ボリュームがダーティなら警告して先に
  `partmove check --repair` を勧める
- 変換後はファイルシステム名を読み戻して NTFS になっていることを確認する

### NTFS → FAT32 (`--to fat32`)

`convert` に逆方向はないので、recluster と同じ「検証つき退避 → 再フォーマット → 戻し」
の 3 工程で変換する (ジャーナルは `kind=fsconvert`、`resume` で再開):

1. **stage**: 全ファイルを `--stage` (別の NTFS ボリューム上のフォルダ) へ移す
   (コピー → SHA-256 照合 → 正式名 → 元を削除)
2. **format**: FormatEx で FAT32 にクイックフォーマット。GPT エントリ・ラベル・
   ドライブ文字はそのまま
3. **restore**: 退避フォルダの中身を戻す (FAT32 には通常ストリームのみ書く) 。
   戻しきるまで退避は消さない — どこで止まっても全ファイルがどちらかに完全な形で残る

- FAT32 には持てないものがある。**4 GiB 以上のファイルは `--accept-loss` 付きでも必ず拒否**。
  それ以外の損失 — 代替データストリーム・既定以外の ACL・ハードリンク (別コピーになる)・
  junction/symlink・EFS・圧縮・スパース属性・FAT で使えない名前 (予約名・末尾ドット/空白・
  禁止文字)・長すぎるパス — は dry run が件数付きで列挙し、`--accept-loss` なしでは拒否、
  ありなら警告して進む (列挙されたものは失われる・落とされる)
- `--stage` は**別のボリューム**の NTFS 上にあること (退避中のバックアップが
  ADS・ACL を完全な形で保持するため)。空き不足・対象自身のボリューム上・ドライブルートは拒否
- ボリュームが 32 GiB を超えると FormatEx は FAT32 を作れない → 拒否。FAT32 の最小クラスタ数
  (65525) を満たせない小さなボリュームも拒否
- フォーマット直前に退避フォルダのファイル数・バイト数をジャーナルと再照合し、合わなければ
  フォーマットしない
- 使用中ファイル・未対応リパースポイント・起動中 Windows・ESP・MSR・回復・ページファイル・
  BitLocker は recluster と同じ保護マトリクスで拒否 (`partops::Op::FsConvert`)
- ジャーナルは対象パーティション内にも退避フォルダ内にも置けない

## PreOS 実行 (`move --preos` / `allocate --preos`) — C: も動かせる実行

C: 自身を含む、動作中の Windows がロックできないボリュームの移動、および C: が
donor・target・間のパーティションに含まれる `allocate`。対象は **move と allocate**
で、ファイル移動をキューに積む `merge --preos`・`split --preos` も同じ予約の仕組みを
使います (それぞれの節を参照。`create`・`delete`・`format` 単独の PreOS 対応は後の段階)。

```
partmove move <disk#> <partition#> (--to <offset> | --by <+/-size>) --preos --apply [--yes]
partmove allocate <disk#> --from <part#> --to <part#> --size <n> --preos --apply [--yes]
partmove preos --status     # 予約・実行状況を表示
partmove preos --cancel     # 予約を全部取り消す (再起動前なら何も起きない。移動が途中なら拒否)
partmove preos --rearm      # 電源断などで中断、または途中で失敗 → 同じイメージでもう一度だけ起動
```

`allocate --preos` は計画 (donor 縮小 → 間のパーティションを右へ → target 拡張) の
うち、PreOS でしかできない部分を 1 つのキューに積む。**donor の縮小は予約時に
稼働中の Windows でオンライン実行する** (通常の allocate と同じ `Resize-Partition`
経路。稼働中の C: も縮小できる)。PreOS の中に NTFS の縮小はない (diskpart の
縮小はイメージ内で失敗が再現したため使わない)。縮小が成功するとキューにはその
ステップが完了済み (`done=1`) として記録され、PreOS は移動と拡張だけを実行する。
拡張も diskpart ではなく自前: GPT エントリの長さを 1 回の
`IOCTL_DISK_SET_DRIVE_LAYOUT_EX` で伸ばしてから `FSCTL_EXTEND_VOLUME` で NTFS を
広げる (restore --part で検証済みの、ロック/ディスマウント → 再マウント待ち →
拡張の流れ)。確認 → オンライン縮小 → 縮小後レイアウトで再検証 → キュー書き込み →
イメージ配置 → 起動武装の順で、武装は最後。縮小後に失敗した場合は「donor は
縮小済みで空き領域が残っている」と次の手順を明示して終了する (武装もキューも
残らない)。未完了の縮小を含むキューは PreOS 側で拒否される (古い/不正なキュー)。

「実行中の Windows 自身が動かされる」は警告に下がるが、縮小限界はオンラインの
縮小と同じものが効く (縮小自体がオンラインで行われるため)。それ以外の拒否
(BitLocker・ページファイル・対応外ディスクなど) も従来どおり。拡張の対象が
BitLocker なら拒否 (PreOS のイメージに BitLocker のドライバはなく、暗号文は
拡張できない。縮小側はオンライン実行なので解除済みなら可)。動かす回復
パーティションが実行中の WinRE なら、無効化・再有効化をキューに入れられない
ため拒否 — 先に `reagentc /disable` してから予約し、実行後に
`reagentc /setreimage ... /enable` で移動先の回復パーティションを指すよう
再有効化する。

流れ:

1. 計画・確認はいつもどおりホストで行う (`--apply` の確認が同意の場所。PreOS 側は
   一切確認しない)
2. 確認後、操作内容を署名付きキューとして書き込む (場所は書き込み対象範囲と重ならない
   パーティションを ESP → 回復 → データ → 別ディスクの順で選択。重なりチェックは
   キュー時と PreOS 起動時の両方で行う)。PreOS 起動時の検証では、予約のあとで
   キューの書き込む範囲 (移動元・移動先、拡張で伸びる範囲) に作られたパーティションが
   あれば拒否し、拡張は書き込む直前にも伸ばす先が空いていることを確かめる (#99)
3. ローカルの `winre.wim` を元に、partmove.exe と起動スクリプトを注入した
   WinRE 派生イメージを毎回作り直し、操作が書き込まないパーティションに置く
   (回復パーティション → C: → 他の NTFS/FAT パーティションの順。動かす C: しか
   空きがないときだけ C: に置き、電源断に WinPE メディアが要ると警告する)
   (winre.wim がない環境では拒否し、ADK の `copype` + `MakeWinPEMedia` で作る
   手順を案内する)
4. 登録済み WinRE エントリをコピーした一時 BCD エントリを作り、
   `bcdedit /bootsequence` で「次の 1 回だけ」起動するよう武装する
   (登録済み WinRE エントリは書き換えない。`reagentc /boottore` は使わない。
   `{bootmgr}` の既定は、C: の移動中だけ PreOS が一時的に書き換える — 下記 6)
5. **自動では再起動しない**。次の再起動で PreOS がキューを実行し、結果を
   `result.txt` に残して Windows に戻る。成功したときは置いたイメージ (`preos.wim`、
   場所は `image.txt` に記録) も PreOS が削除する。失敗・中断のときは `--rearm` で
   使うので残す (v0.3.9 以前は成功後もデータパーティションに残っていた。#75)。各ステップと 5% ごとのコピー進捗は
   `run.log` に追記され、`partmove preos --status` で表示される。`--status` は読み取りだけで、
   全体を 5 分で打ち切る (ESP のマウントは 2 分、`bcdedit` は 1 分)。予期しない電源断の直後は
   Windows が ESP の修復などでまだ忙しいことがあり、そこで待ち続けずに、どの段階で止まったかを
   示すエラーで返る (#60)。環境変数 `PARTMOVE_TRACE=1` を付けると各段階を時刻つきで stderr に出す
6. 途中で落ちてもジャーナルで再開する (PreOS 側は `wpeutil reboot` で必ず戻る)。
   PreOS は起動のたびに回数を `boots.txt` に記録し、2 回目までは開始直後に
   自分自身を次の 1 回だけ起動するよう武装し直す (`bcdedit /bootsequence`、
   実行の終わりで解除)。電源断の後はそのまま PreOS に戻って続きを実行するので、
   C: の移動でも人手は要らない。3 回目の起動では武装しない (起動ループ防止):
   それも途中で落ちたら Windows から `--rearm` する (回数はリセットされ、次の起動が 1 回目になる)。
   C: を動かすステップの直前には、PreOS が `{bootmgr}` の既定を自分のエントリに
   切り替える (元の既定はキューの `default.txt` に保存)。そのステップが終わるか、
   実行が (成功・失敗どちらでも) 終わると元に戻す。C: が半分動いている間は、
   電源がどこで落ちても (WinPE の起動中、3 回目以降でも) 次の起動は PreOS に戻る。
   Windows 側の `--cancel` などの後始末も、既定が残っていれば元に戻す
7. 移動が途中の間 (`interrupted`、または途中で `failed`) は `--cancel` を拒否する。
   そのジャーナルだけがコピーの進み具合を知っていて、消すとパーティションが MOVING・
   隠したまま取り残されるため。原因を直して `--rearm` → 再起動で最後まで実行する
   (失敗後の `--rearm` は result.txt を消してから武装し直す)

**予約したら「シャットダウン」ではなく「再起動」する (#99)。** 高速スタートアップが
有効 (Windows 10/11 の既定) だと、シャットダウンは Windows の kernel を hiberfil.sys に
休止させる。再開した Windows はメモリに残ったパーティション表とファイルシステムの
キャッシュを信じるので、その間に PreOS がディスクを書き換えると壊れる。そのため:

- 予約時: 休止状態か高速スタートアップが有効なら「再起動を使う」警告を出す
  (`preos_hibernation` チェック)。実行中の Windows のシステム ボリュームが BitLocker で
  暗号化されていて hiberfil.sys があるときは拒否する — PreOS のイメージには BitLocker の
  ドライバがなく、休止中かどうかを確かめられないため。`partmove hibernate --off --apply`
  (GUI ではボタン) で休止状態を無効にしてから予約し、終わったら `powercfg /h on` で戻す
- システム ボリューム以外の BitLocker ボリュームも PreOS からは読めない (別の Windows が
  休止していても見えない)。そこで予約時に 1 つずつ確かめる: ロック解除済みで
  hiberfil.sys に休止イメージがなければ通す。ただし Windows がインストールされている
  暗号化ボリュームは通さない (予約のあとで起動して休止させても、PreOS からは見えない)。
  ロック中・読めない・休止イメージがある・
  GPT でないディスクにある (PreOS で照合できない) ときは拒否する
  (`preos_encrypted` チェック。ロックを解除する、休止中の Windows を起動して完全に
  シャットダウンする、またはそのディスクを外してから予約し直す)。開けない・パーティションを
  読めないディスク (カードリーダーの空きスロットは除く) も、確かめられないので拒否する
- 暗号化されていないほかのボリュームも、予約時に `hiberfil.sys` を読む。休止イメージがある、
  または読めないとき、また NTFS なのにボリュームとして見えていない (オフラインのディスクなど)
  ときは、キュー・イメージ・ブート エントリを書く前 (`allocate --preos` では
  縮小の前) に拒否する (`preos_other_hiber` チェック)。PreOS も起動時にもう一度確かめる
- 予約時に、予約した Windows のシステム パーティション (ディスク GUID・パーティション
  GUID と、そのとき hiberfil.sys があったか) と、確かめた BitLocker パーティションの
  一覧をキューの隣の `windows.txt` に記録する。`--rearm` は同じチェックをやり直して
  `windows.txt` を書き直す (予約のあとで休止状態を有効にした暗号化 C: はここで止まる)
- PreOS は最初の書き込みの前に、見えるボリュームすべての `hiberfil.sys` の署名を読む
  (`HIBR`/`hibr` = 休止イメージ、`HORM` = 起動のたびに再開するイメージ、`RSTR`/`rstr` =
  途中で止まった再開、ほかに古い `wake`/`WAKE`/`watr`。再開に成功すると先頭ページは
  ゼロになる)。予約した Windows のシステム ボリュームに休止イメージがある・確かめられ
  ない、ほかのボリューム (別の Windows) に休止イメージがある・`hiberfil.sys` を読めない、
  `windows.txt` にない BitLocker パーティション (予約のあとで付けたディスクなど) がある、
  またはパーティションを読めないディスクがあるときは、**何も書かず
  に** (result.txt・ログ・次の起動の武装も書かない。キューを置いたボリュームも休止中の
  Windows がマウントしていたものなので) 再起動し、休止していた Windows がそのまま再開
  する。`preos --status` は「予約済み・使われたが実行されていない」と出すので、
  `--rearm` してから再起動する (GUI ではバナーの「再開する」ボタン)
- C: の移動中 (既定が PreOS に切り替わっている間、または C: が移動途中) は、予約した
  Windows 自身のボリュームについては、拒否すると起動のたびに戻ってくるか C: が取り残される
  ので、確かめずに続ける。既定が切り替わっている間は、ほかの理由 (別の Windows の休止
  など。切り替えのあとで休止したかもしれない) は拒否する。その Windows をブート メニュー
  から起動して完全にシャットダウンすれば、次の起動で移動が続く。切り替えられなかった
  ときの移動途中は、拒否すると次の起動が移動途中の C: の Windows に向かうので、どの理由
  でも続ける。切り替えは
  `default.txt` があるだけでは認めず、ブートマネージャーの既定がいま起動した PreOS の
  項目であることを bcdedit で確かめる (確かめられなければ切り替えなしとして拒否する)。そこまで来た
  起動はこの確認を通っていて、その後 Windows は起動していない。`spec/PreOS.tla` の
  NoWriteUnderHiber (休止中の Windows の下では何も書かない) を確かめている。確認を
  外した BugNoHiberCheck では破れる
- 制限: WinPE が起動してボリュームをマウントすること自体は止められない (NTFS は
  マウント時にログを再生することがある)。予約後は必ず「再起動」を使うこと
- 制限: C: が暗号化されているとき、PreOS が頼れるのは予約時 (または `--rearm` 時) の
  「休止状態は無効」という記録だけ。そのあとで休止状態を有効にしてシャットダウンすると、
  PreOS には分からない。実行が終わるまで休止状態は無効のままにしておくこと (下の資料
  どおりならブートマネージャーが先に Windows を再開させるが、未確認)
- 資料上は、休止イメージがあるとブートマネージャーは起動項目 (PreOS の bootsequence)
  を選ぶ前に Windows を再開させる。その場合 PreOS は起動せず、武装は次の再起動まで
  残る。テスト用の VMware の VM はファームウェアが休止 (S4) をサポートしないため、
  実際の高速スタートアップのシャットダウンからの経路は確認できておらず、拒否は偽の
  休止イメージで確認している (下記の検証結果)

**C: を動かす前に `partmove media` で WinPE メディアを作っておくこと。** C: の移動が
途中で止まると、Windows は半分動いた C: から起動できないので `--rearm` もできない。
電源断は既定の切り替え (上記 6) で PreOS に戻るが、ステップが失敗した場合、または
既定を書き換えられなかった場合 (`run.log` に `not pinning` と出る) は、メディアから
起動して `partmove preos-run` で続きを実行する。`spec/PreOS.tla` では
BugSysMoveBootLimit / BugSysMoveBootWindow (既定を切り替えない場合の 3 回目の電源断と
WinPE 起動中の電源断) が SysMoveFallback / SysMoveFallbackDeep で解消されることを確かめている。
代償: その間に WinPE が毎回同じ所で落ちるなら、起動回数の上限を越えても PreOS に
戻り続ける (半分動いた C: からは Windows も起動できないので、メディアで直すことになる)

**注意:** C: を動かすとき、PreOS のイメージは C: の外 (回復パーティション、
なければ D: などのデータパーティション) に置く。回復パーティションは winre.wim
ぎりぎりの大きさのことが多いので、別のパーティションに 1 GB 程度の空きを作っておくこと。
C: しか空きがないと、イメージは動かす C: に置かれ (`no room for the PreOS image outside`
の警告)、移動中の電源断では bootmgr が半分動いた C: からイメージを読めない (0xc000000f)。
その場合はメディアから `partmove preos-run` で続きを実行する。v0.3.9 以前は回復
パーティションに空きがないと常に C: に置いていたため、C: の移動中の自動再開は効かなかった (#63)

BitLocker: 暗号化されたパーティション (C: を含む) は起動時実行なら暗号化したまま移動できる
(イメージでは BitLocker のドライバ fvevol を無効にしてある)。起動中の Windows の C: は、保護を
一時停止してから予約する (`manage-bde -protectors -disable C: -RebootCount 2`。保護が有効なら
予約の前に拒否して手順を案内する)。キューは暗号化されていないパーティション (通常は ESP) に置く。
詳しくは下記「BitLocker / デバイスの暗号化」

GUI では: 「パーティションを移動」の計画が「Windows が使用中」か BitLocker で拒否されたとき、
「再起動して実行 (起動時実行)」の提案が出る。予約後は「今すぐ再起動」(もう一度
確認してから 10 秒後に再起動) と「あとで再起動」を選べる。予約・中断・結果は
起動時にホーム画面のバナーで知らせ、そこから取り消し (`preos --cancel`)・
再開 (`preos --rearm`)・再起動ができる。移動が途中のとき (中断、または途中で失敗) は
取り消しを出さず再開だけを出す。C: の計画には WinPE メディアを先に作る案内が付く。

## WinPE ブートメディア (`partmove media`) — Windows が起動しないとき用

ローカルの `winre.wim` (PreOS と同じイメージ源) に partmove.exe と ssdclone.exe、
対話シェルを起動するランチャーを注入した、手動起動の WinPE メディアを作る。
Windows が起動しなくなったとき、稼働中の Windows に触られたくない操作をすると
きに使う。キューの自動実行も自動再起動もしない — 起動するとバナー付きの
コマンドプロンプトが開き、partmove / ssdclone が PATH に入った状態で待つ
(PreOS のキューが残っていれば `partmove preos-run` で実行できる)。
UEFI・x64 専用。winre.wim がない環境では PreOS と同じく ADK の手順を案内して拒否。
PreOS と同じく BitLocker のドライバ (fvevol) を無効にしたイメージなので、暗号化された
パーティションの移動を続けられる代わりに、BitLocker のロック解除はできない。

まずメディアを用意する: FAT32 でフォーマットした USB メモリを自分で作る
(partmove はフォーマットもパーティション作成もしない)。

```
partmove media --to E: [--apply] [--overwrite]            # FAT32 ボリュームへ直接書き込み
partmove media --dir <フォルダ> [--iso <file>] [--apply]  # 空/新規フォルダへツリーを作成
partmove media --iso <file> [--apply]                    # ADK の oscdimg で .iso まで作成
```

- `--to`: 既存の FAT32 ボリュームに 4 ファイルのメディアツリー
  (`\EFI\Boot\bootx64.efi`、`\boot\boot.sdi`、`\sources\boot.wim`、生成した
  `\EFI\Microsoft\Boot\BCD`) を書き込む。FAT32 以外、システムディスク上の
  ボリューム、PreOS キューのあるボリューム、空き不足、既存ファイル
  (`--overwrite` なし) は全部拒否
- `--dir`: 自分で焼く・変換する用にフォルダへツリーを作成
- `--iso`: ADK の oscdimg.exe がある環境だけ。UEFI ブートの .iso を作る
  (何もダウンロードしない。oscdimg か efisys.bin がなければ理由を出して拒否)
- `--apply` なしでは計画の表示だけ (イメージのソース・各ファイルのサイズ・
  空き容量)。管理者権限が必要 (DISM でイメージをマウントするため)

Secure Boot: ブートマネージャは Microsoft 署名済みの `bootmgfw.efi`
(`C:\Windows\Boot\EFI`) をそのまま使うので、Secure Boot が有効なまま起動できる。

GUI では左ナビの「WinPE ブートメディア」から同じことができる。保存先は
FAT32 ボリューム (システムディスク以外のものだけ選べる)・空のフォルダ・
.iso の 3 択で、oscdimg.exe がない環境では .iso は選べない。計画には
イメージ元・各ファイルとサイズ・合計と空きが出て、拒否は理由と対処つきの
チェック項目として表示される。できあがったメディアはファームウェアの
ブートメニューで USB メモリを選んで起動する (Secure Boot は有効のまま)。
起動すると partmove / ssdclone が使えるコマンドプロンプトが開く。

通常のメディアは起動時に何も自動実行しない。環境変数 `PARTMOVE_MEDIA_TEST_HOOK=1`
を付けて作ったときだけ、起動時に全ドライブの `\media-test.cmd` を探して実行する
テスト用フックが入る (VMware テスト専用。普段使いのメディアでは付けないこと)。

## 診断情報 (`partmove diag`) — バグ報告用

```
partmove diag [--out <zip>] [--json]
```

調べるだけで何も書き換えない (ディスク・BCD・回復環境のどれにも書き込まない)。
管理者で実行すると、次をまとめた zip を作る (既定はカレントフォルダの
`disk-manage-diag-<日時>.zip`。GUI ではログ画面「問題を報告」の「診断ファイルを作る」から
`%ProgramData%\disk-manage\diag\` に作られ、エクスプローラーで表示される)。

| ファイル | 内容 |
|---|---|
| `manifest.txt` | partmove のバージョン、作成日時、各ファイルの説明と大きさ (取れなかったものは理由) |
| `system.txt` | Windows のエディション・ビルド、ファームウェア (UEFI/BIOS)、WinPE か、管理者か、ロケール |
| `disks.txt` / `disks.json` / `list-<N>.txt` | `partmove disks` (`--json`) と各ディスクの `partmove list` |
| `preos-status.txt` | `partmove preos --status` (実行ログ込み) |
| `bcdedit-enum-all.txt` / `reagentc-info.txt` / `manage-bde-status.txt` | BCD・回復環境・BitLocker の状態 |
| `partitions.txt` / `volumes.txt` | `Get-Partition` / `Get-Volume` |
| `logs/`・`programdata/` | `%ProgramData%\disk-manage` の実行ログ、ジャーナル、状態ファイル (8 MiB を超えるものは末尾だけ) |
| `cwd/partmove.journal` | カレントフォルダのジャーナル (あれば) |
| `preos-queue/` | PreOS キュー (ESP 上の queue / journal / result / run.log など。予約があるときだけ) |

**伏せ字:** ディスクのシリアル番号は `<serial-1>` などに、ユーザー名 (`\Users\<名前>` を含む)
は `<user>` に、コンピューター名は `<computer>` に置き換えてから zip に入れる。ボリュームの
GUID やパーティションの大きさ、BitLocker の保護機能の ID などはそのまま残るので、気になる
場合は貼る前に zip の中身を確かめてほしい (回復パスワードそのものは含まれない)。
各コマンドには時間制限があり (Windows のツールは 2 分、partmove 自身の一覧は約 7 分)、
固まったものはエラーとして manifest に書かれ、残りはそのまま集める。

## 安全設計

| 仕組み | 理由 |
|---|---|
| コピー前に GPT タイプを専用 GUID (`MOVING`) に変更 | クラッシュ→再起動しても Windows が半端な位置の FS をマウント・修復しない |
| さらに NTFS の主・予備ブートセクタの OEM ID を `PARTMOVE` に書き換え、完了時に戻す | タイプ変更だけでは Windows が旧位置の NTFS をマウントし、予備ブートセクタをコピー済みデータの上に書き戻すことがあった (VM の電源断テストで確認) |
| 完了時は移動先の主・予備ブートセクタを戻してから GPT を書き換える。例外は「長さ - 1 セクタ」だけ左へ動かすときで、予備ブートセクタは GPT のあとに戻す (そのとき移動先のボリュームがもうマウントされていたら、ロック・マウント解除してから書き直す) | GPT を書き換えた瞬間から、Windows は移動先のボリュームをマウントできる。マウントされると、そのボリュームの範囲へのディスク直接の書き込みは拒否される (Win32 error 5)。オンラインの移動が 100% のあとの最後の書き込みで止まったことがある (VM で確認、#103)。例外の場合は、移動先の予備ブートセクタが GPT がまだ指している先頭セクタと重なる。先に戻すと、その瞬間に電源が落ちれば旧位置が NTFS として見えてしまう (TLA+ と PBT で発見) |
| 各チャンクの書き込み後、ジャーナル保存前にディスクの書き込みキャッシュを flush | ジャーナルが進んだのにデータがキャッシュに残ったまま電源断、を防ぐ |
| ボリュームを lock + dismount し、完了まで保持 | 移動中の書き込み・再マウントを防ぐ |
| NTFS ならロック + ディスマウント後にディスク上の `$Bitmap` を読み、使用中クラスタ + ブート領域だけをコピー。その範囲はジャーナルに記録する | 空き領域のコピーを省く。コピーを始めた後は、中断しても必ず同じ範囲で再開する |
| チャンク ≤ 移動距離 | 書きかけのチャンクを再コピーしても未コピーの元データを壊さない (冪等) |
| チャンクごとにジャーナルを fsync + atomic rename | どこで落ちても再開できる |
| 再開時に GUID / 位置 / 長さ / タイプをジャーナルと照合 | 別ディスク・別状態のジャーナルで盲目的にコピーしない |
| 開始位置とタイプは 1 回の `IOCTL_DISK_SET_DRIVE_LAYOUT_EX` で同時に戻す | 中間状態が存在しない |
| PreOS キューは SHA-256 + GUID 検証、署名なし・管理者保護の場所 | 改ざん・別ディスクのキューで書き込まない |
| キュー/ジャーナルの置き場は全書き込み範囲と非交差、キュー時と PreOS 起動時に再検証 | 単一ディスクでもジャーナルを壊さず置ける |
| BCD は WinRE エントリのコピー + ワンショット bootsequence | データの移動では既定に触れず、失敗しても必ず通常ブートに戻る |
| C: の移動中だけ `{bootmgr}` の既定を PreOS エントリへ (元の値を先に保存、終了・失敗・後始末で戻す) | 半分動いた C: の Windows を起動しない |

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
     `partmove resize <disk#> <C: の番号> --by +<n>G --allow-system-disk --apply` で広げるか、
     管理者 PowerShell で C を広げる (diskpart なら `select volume C` → `extend`):
     ```
     Resize-Partition -DriveLetter C -Size (Get-PartitionSupportedSize -DriveLetter C).SizeMax
     ```
   - 付けずに複製した場合、増えた容量は末尾に未割り当てとして残る。D を `partmove resize` で
     拡張するか、`partmove` で回復/D を後ろへスライドしてから C を拡張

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
/ diskpart `extend` / `partmove resize` — どれも中身は同じ `Resize-Partition`) で広げる。
起動中のボリュームをパーティション表と NTFS ごと拡張する処理は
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
最後のパーティションが宛先に収まらない、起動中の Windows の C: が BitLocker で暗号化されている
(`--decrypt` なしの場合。使用中の C: はロックできず、生コピーでは稼働中の不整合な状態になるため。手順は下の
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
  入れ替え後に元ディスクを外付けでつなぐ場合も同様。2 台目のディスクとして使うなら、
  管理者 PowerShell で `Set-Disk -Number <N> -IsOffline $false` を実行するとオンラインになる
  (完了メッセージと GUI の完了画面にもコマンドを表示する)
- 複製先の初回マウント時、NTFS ボリュームで volsnap のイベント 29 (「検出時にシャドウ コピーが中止されました」)
  が記録されることがある。ゼロ埋めした VSS ストアを volsnap が破棄した記録で、以後は出ず、VSS は普通に使える

## BitLocker / デバイスの暗号化

Windows 11 の新しい PC では「デバイスの暗号化」(BitLocker) が最初から有効なことが多い。暗号化された
パーティション (ブートセクタが `-FVE-FS-`) も、解除せずに次のように扱う (実験的):

| 操作 | 扱い | 条件 |
|---|---|---|
| 縮小・拡張 (`resize`・`allocate` のドナーとターゲット) | Windows (`Resize-Partition`) に任せる。BitLocker は暗号化したままのボリュームの縮小・拡張に対応している。拡張した直後は BitLocker が増えた領域をバックグラウンドで暗号化するので、それが終わるまで (`manage-bde -status` が「完全に暗号化されています」に戻るまで) 次の縮小・拡張は拒否される | ロック解除済みで、暗号化/解除の途中でないこと。ロック中なら `manage-bde -unlock X: -RecoveryPassword <回復キー>` の案内を出して拒否 |
| 移動、起動時実行 (`move ... --preos`。C: も) | **暗号化したまま丸ごと移動する**。起動時実行のイメージでは BitLocker のドライバ (fvevol) を無効にしてあるので、暗号文をそのままバイト単位で動かせる。移動後も同じパスワード・回復キーで開ける。NTFS の使用中領域だけを選べないため、パーティション全体をコピーする (32 GiB の C: で約 21 分) | 暗号化/解除の途中でないこと。起動中の Windows の C: は保護を一時停止してあること (`manage-bde -protectors -disable C: -RebootCount 2`。保護が有効なら手順を案内して拒否)。回復キーは事前に控える (`manage-bde -protectors -get C:`) |
| 起動時実行での縮小・拡張 (`allocate ... --preos` の donor・target) | **できない**。暗号文はサイズ変更できない (イメージには BitLocker のドライバがない) ので拒否。暗号化パーティションが動くだけなら移動と同じく可能 | 解除してから予約し直す (`manage-bde -off`) |
| 移動、Windows の実行中 (`move`・`allocate` の移動) | **できない**。何も書かずに拒否し、起動時実行 (`--preos`、GUI では「再起動して実行」) か、解除してからの移動 (`manage-bde -off`) を案内する | — |
| 複製 (`ssdclone`)、C: 以外 | ボリュームを**ロック (マウント解除) して丸ごとコピー**。宛先でも暗号化されたまま、同じパスワード・回復キーで開ける | 暗号化/解除の途中でないこと。使用中のファイルがあるとロックできず拒否 |
| 複製 (`ssdclone`)、起動中の C: | 使用中でロックできないため、生コピーはしない。`--decrypt` (下記) で平文として複製するか、解除してから複製する | — |

複製先では、自動ロック解除のないデータボリュームはロックされた状態で現れる。パスワードか
回復キーで開く (`manage-bde -protectors -get D:` で控えておく)。

Windows の実行中に移動できない理由: Windows の BitLocker ドライバ (fvevol) は、暗号化ボリュームの
領域へのディスク直接の書き込みを止める。VMware で確かめたところ、ボリュームをロックしてマウントを
外しても、パーティションの種類を書き換えてボリュームとして見えなくしても、再起動しても、FVE
メタデータの領域への書き込みは失敗し (`0x80310000` FVE_E_LOCKED_VOLUME ほか)、ボリュームヘッダへの
書き込みはエラーなしで捨てられた。WinRE 由来のイメージにも同じドライバが入っている。そこで起動時
実行のイメージ (と `partmove media` のメディア) を作るとき、イメージ内のレジストリで fvevol の
サービスを無効にし、ボリュームのフィルタ (`LowerFilters`) からも外す。このイメージの中では暗号化
ボリュームはただのバイト列になり、移動できる。代わりに、このイメージ/メディアでは BitLocker の
ロック解除 (`manage-bde -unlock`) はできない。
(複製は宛先にまだボリュームがなく、読み取りは止められないので、Windows 上でも暗号化したままコピーできる)

移動の途中でもボリュームヘッダ (`-FVE-FS-`) は隠しておき (NTFS と同じく先頭と末尾のセクタ)、
完了時に戻す。途中で電源が落ちても、再実行で続きから完了する (PBT で全操作の途中クラッシュを確認)。

起動中の C: が暗号化されていると、ssdclone は (`--decrypt` なしでは) dry run の時点で拒否し、
次の手順を表示する:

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
| 4Kn (論理セクタ 4096 B) | **検証済み (VHDX)**。4Kn VHDX で partmove の移動 (途中クラッシュ → 再開を含む)、MBR ⇔ GPT 変換、4Kn → 4Kn の複製が通る (ブートセクタ読み取りの修正 #104 の後に再確認)。物理 4Kn ディスクでは未検証 |
| MBR ディスク | **拒否** (移動・複製・作成など)。`disk N is an MBR disk` と分かりやすく失敗する。ただしデータディスクなら `partmove convert --to gpt` で中身を消さずに GPT 化できる ([convert](#convert-mbr--gpt-変換)。稼働中のシステムディスクの MBR → GPT は `--to gpt --allow-system-disk` で mbr2gpt 経由、GPT → MBR は未対応) |
| ダイナミックディスク (LDM)・Storage Spaces | **拒否**。GPT タイプ GUID / MBR タイプバイトで検出し `dynamic disks are not supported` / `Storage Spaces are not supported`。ボリュームが他のディスクにまたがりうるメタデータをツールが解釈しないため (単体テストで網羅。実ディスクでの確認はこの Windows では `convert dynamic` が使えず未実施) |
| 論理セクタサイズが違う複製 (512 ↔ 4Kn) | **拒否**。GPT と NTFS ブートセクタの LBA は論理セクタ単位のため |
| Windows 10 | **一部のみ確認** (拒否はしない)。Windows 10 22H2 評価版は、デュアルブート VM の 2 つ目の OS として、partmove で動かしたパーティションからそのまま起動することを確認 (下記「デュアルブート」)。Windows 10 上で partmove・ssdclone・GUI を実行するのは未検証 |
| Intel RST / VMD (RAID モード) 配下の NVMe | **未検証**。ディスク番号の列挙や IOCTL が通るか未確認 |
| 表示言語 | **日本語・英語**。GUI と CLI のメッセージ (事前チェックの項目名・理由・対処、エラー) は Windows の表示言語が日本語なら日本語、それ以外は英語。環境変数 `DISK_MANAGE_LANG=ja` / `en` で固定できる (GUI は自分の言語をこの変数で CLI に渡す)。`--json` のキー・チェックの `id`・`code` は言語によらず同じ |
| BIOS (レガシー) 起動の PC | **起動時実行と WinPE ブートメディアは対応しない** (UEFI のみ)。BIOS で起動するシステムディスクは MBR で、MBR ディスクはそもそも移動・複製の対象外のため、BIOS 用の起動経路だけ用意しても使える場面がない。Windows 11 は UEFI 必須でもある。稼働中の Windows からデータディスクを操作する機能は、ファームウェアによらず使える |
| ARM64 (Windows on ARM) | **対応しない** (x64 バイナリのみ配布)。ARM64 の実機・VM での試験環境がなく、WinRE / ブートファイル (`bootaa64.efi`) の扱いも別になるため。x64 エミュレーションでの動作も未検証。要望があれば Issue へ |
| 物理ディスク全般 | **実績は少数**。SATA SSD 480 GB のシステムディスクで `allocate` が GUI (D: → C: 19 GiB) と CLI (20 GiB) で完了。USB カードリーダーの 32 GB SD カードで `partmove move`・`allocate`・`ssdclone` (宛先、データの複製のみ) が完了 (下記「実機」)。起動時実行と WinPE ブートメディア、`ssdclone` で複製したシステムディスクからの起動、NVMe は物理環境で未検証 (#57)。VHDX と VMware 仮想ディスクでは検証済み |

# 検証

## 機能ごとのテスト状況

✅ = 確認済み、— = 未確認。VHDX はホストに接続した仮想ディスク、VMware は仮想マシンの中で稼働中の
Windows 11 から実行したもの、実機は物理ディスク (SATA SSD 480 GB のシステムディスクと、USB カードリーダーの 32 GB SD カード) です。

| 機能 / 項目 | VHDX | VMware | 実機 | 備考 |
|---|---|---|---|---|
| **C: を広げる** (`allocate`、GUI) | — | ✅ 30 GiB | ✅ 19 GiB | VMware は WebView2 経由で実物の GUI を操作。実機は v0.3.2 で WinRE の手順が失敗し、v0.3.3 の再開で完了 |
| C: を広げる (`allocate`、CLI) | — | ✅ 30 GiB | ✅ 20 GiB / USB 1 GiB | GUI は内部でこの CLI を呼ぶ。実機のログは「利用例」に掲載。USB はシステムディスク以外で縮小 → スライド ×2 → 拡張 |
| 稼働中のシステムディスク上での移動 | — | ✅ | ✅ | C: を使いながら D: と回復パーティションをずらす |
| パーティションの移動 (`partmove move`) | ✅ 512e / 4Kn | ✅ | ✅ USB | USB は SD カード上の 12 GiB を +2 GiB 移動。システムディスクでは `allocate` の一部として動作。NTFS の使用中クラスタだけのコピー (#31) は VHDX の move・クラッシュ再開・4Kn・allocate で確認 (300 MiB の空き NTFS は 11.1 MiB だけコピー) |
| 途中で止まった作業の再開 (`resume`) | ✅ 強制終了 → 再開 | ✅ エラー → 再開 | ✅ エラー → 再開 | 電源断そのものはモデル検査と PBT で確認 |
| 回復パーティションの移動と WinRE の再有効化 | — | ✅ | ✅ | VMware はセットアップ式の WinRE (v0.3.3 の修正) と `/setreimage` 式の両方 |
| デュアルブート (移動した D: の Windows が起動) | — | ✅ Win10 | ✅ Win7 | 実機は 2 回の移動 (計 39 GiB) のあと、D: の Windows 7 がそのまま起動。BCD の修正は不要 |
| ページファイルを C: へ移す (GUI のボタン、再起動、取り消し) | — | ✅ | ✅ | C: の空きが足りないときの拒否は VMware で確認 |
| 事前チェックでの拒否 (ページファイルなど) | — | ✅ | ✅ | 理由と対処を GUI に表示 |
| MBR・ダイナミックディスク・512 ↔ 4Kn の拒否 | ✅ | — | ✅ MBR | ディスクが無傷のことも確認。実機は MBR の SD カード (`move`、`ssdclone` の宛先) と HDD (`allocate`) |
| パーティションの作成・削除・フォーマット | ✅ | — | — | NTFS・exFAT のフォーマット、マウント中の削除、ESP/MSR/回復の拒否と `--force-system` |
| パーティションのコピー (`copy`) | ✅ | — | — | マウント中の NTFS を VSS 経由で別 VHDX へ同サイズ・+1 GiB (NTFS 拡張) でコピー、ハッシュ + chkdsk、拒否。配置・サイズ規則・クラッシュ順序は PBT |
| バックアップ・復元 (`backup` / `restore` / `image-info`) | ✅ | — | — ドライランのみ | VSS 経由のバックアップ (圧縮あり/なし) → image-info --verify → 別 VHDX へ `--new` 復元・大きい既存パーティションへの `--part` 上書き + NTFS 拡張、ハッシュ + chkdsk、破損イメージ・出力先 = 対象上の拒否。形式の往復・1 バイト破損・切り詰めの検出はユニットテスト。増分 (`--base`) は全量 → 変更 → 増分 1 → 変更 → 増分 2 (圧縮) のチェーンを組み、増分 2・増分 1 それぞれからの復元がその時点のファイル群とハッシュ一致 + chkdsk、増分が全量より十分小さいこと、中間リンクの破損・欠落・別パーティション `--base`・不正リンク `--base` が何も書かずに拒否されることも VHDX で確認 (`tests/backup-incr-vhdx-test.ps1`)。ブロックマップ差分・チェーン解決・ブロック選択・v1 base のマップ再導出はユニットテスト、「任意の書き込み列 → 全量 + 増分 n 個 → 復元 == 最後の状態」は PBT (`tests/image_pbt.rs`) |
| スケジュール実行のバックアップ (`schedule`) | — | ✅ | — ドライランのみ | CLI のみ。定義の機械用テキスト往復・名前/時刻/曜日/パス/制御文字の検証・タスク XML・次回時刻・厳密なファイル名パターン・チェーン構築・全量/増分判定・チェーン単位の保持選択・last.txt の往復はユニットテスト、「保持は残すチェーンも所有外のファイルも選ばない・最新チェーンは常に丸ごと残る・増分の base は常に構造的に完全なチェーンの末尾・前方一致する別定義名 (`data` vs `data-x`) は決して触れない」は PBT (`tests/schedule_pbt.rs`)。インストール外の exe の拒否・ドライランの判定表示・保護でない定義置き場の拒否 (fail closed) はホストで確認。SYSTEM タスクの実行・増分/全量の切り替わり・保持・イメージ DACL・`list` の last 表示・ツイン定義の非干渉・icacls 拒否 (定義置き場と保存先)・保存先フォルダの作成と、ユーザーが変更できる既存フォルダ/ジャンクションの拒否・ユーザーが書ける有効なイメージを base にも削除対象にもしないこと・保存先のドライブ文字に別のボリューム (add が作ったのとそっくりのフォルダ付き) や、保存先ボリュームのバイト単位の複製 (同じボリューム GUID、鍵の差し替え・欠落) が来たときの拒否 (何も書かない)・`remove` は VMware (`tests/vmware/schedule-test.ps1`) |
| ドライブ文字・ラベル・タイプ・属性・アライメント確認 | ✅ | — | — | `letter`/`label`/`set-type`/`set-attr`/`align-check` と拒否 (起動中の Windows・MSR・MBR など)。FAT32 ラベルは大文字で保存される |
| パーティションの縮小・拡張 (`resize`) | ✅ | — | — | データパーティションの縮小・拡張、回復パーティション (Windows が縮められない)・非 NTFS などの拒否 |
| 縮小の妨げの診断 (ページファイル・休止状態・復元ポイント) | ✅ 復元ポイント | — | — | 縮小下限を超える要求で、妨げになっているものと対処 (`shadows --delete` / `hibernate --off`) を表示。ページファイル・hiberfil の実行は VMware で未確認 |
| OS の移行 (`ssdclone`) → 複製だけで起動 | ✅ データボリューム | ✅ | ✅ USB 宛先 (データ) | 読み戻し照合、ハッシュ、`Repair-Volume`。実機は VHDX → SD カードの複製のみで、起動はまだ |
| 移行しながら C: を広げる (`--grow-c`) | — | ✅ | — | |
| BitLocker のまま移行 (`--decrypt`) | — | ✅ データ / OS | — | 実験的 |
| BitLocker のデータボリュームを暗号化したまま複製 (`ssdclone`) | — | ✅ データ | — | 実験的。ロックして丸ごとコピー → 複製から起動し、元の回復キーでロック解除・ハッシュ一致 (`boot-test.ps1 -BitLocker keep`) |
| BitLocker ボリュームの縮小・拡張、Windows 実行中の移動の拒否 | — | ✅ データ | — | 実験的。暗号化したまま -128M/+128M、ロック中は拒否、実行中の移動 (dry run も) は何も書かずに拒否、解除後にハッシュ一致 (`preos-test.ps1 -Stage bde`)。fvevol が生書き込みを止めることも VMware で確認 |
| BitLocker ボリュームを暗号化したまま起動時実行で移動 | — | ✅ データ / C: | — | 実験的。Data (回復パスワード) を +256 MiB → 元の回復キーでロック解除・ハッシュ一致・NoErrorsFound (`-Stage bdemove`)。C: (パスワード保護、TPM なし) を暗号化したまま縮小 → 保護が有効な間は拒否 → 一時停止して +256 MiB → 移動後の C: から起動・FullyEncrypted・ハッシュ一致・NoErrorsFound・WinRE 有効 → 拡張して暗号化完了 → 解除 (`-Stage bdec`) |
| 診断情報の収集 (`diag`) | — | ✅ | — | 起動時実行を予約した状態で zip を作成 → 一覧・ログ・BCD・PreOS のキューが揃い、集められなかったファイルなし、ディスクのシリアル番号・コンピューター名が残っていない、`--json`、既存の `--out` は上書きせず拒否 (`-Stage diag`)。GUI でもログ画面の「診断ファイルを作る」→ 管理者として実行され、zip のパスと件数が表示され、ユーザー名も残らないことを確認 (`dualboot-test.ps1 -Stage diaggui`)。伏せ字の規則は PBT でも検証 |
| 表示言語 (日本語・英語) | — | ✅ | — | 英語版 Windows 11 の VM で、GUI がそのまま英語で起動し、ログ画面の「診断ファイルを作る」が通って画面に日本語が残っていない (`-Stage diaggui -GuiLang en`)。`DISK_MANAGE_LANG=ja` では同じ VM で日本語になる (GUI の VM テストはこれで日本語の文言を照合)。モック UI の全 82 画面を英語で表示して日本語が残らないこと、英語モードの CLI のチェック・BitLocker の案内に日本語が残らないこと (`tests/lang_en.rs`) も確認 |
| VSS スナップショット | ✅ | ✅ | ✅ 読み取りのみ | 実機は X: (HDD) で `examples/vss_probe.rs` |
| MBR ⇔ GPT 変換 (`convert`) | ✅ 512e / 4Kn | — | — | プライマリ + 論理 ×2 の往復、両方向の途中クラッシュ → 再実行で完了、ハッシュ + chkdsk。クラッシュ安全性と変換規則は PBT でも検証 (下記) |
| システムディスクの MBR → GPT (`convert --allow-system-disk`、mbr2gpt 経由) | — | ✅ BIOS → UEFI | — | 実験的。BIOS 起動の MBR の Windows 11 (System Reserved アクティブ + Windows + 回復 0x27、SATA) で、フラグなし・`--json --apply` で `--yes` なし・BitLocker の保護が有効な間 (dry run と `--apply`) の拒否を確認 (どれもディスクは MBR のまま) → 保護を中断すると dry run が警告つきで通り `mbr2gpt /validate` も成功 → `--apply` で mbr2gpt が 23 秒で完了、partmove の事後検証も OK (C: がちょうど 100 MiB 縮んでその直後に ESP、全パーティションの開始位置は不変、回復は回復タイプのまま) → VM のファームウェアを UEFI に切り替えて起動: `winload.efi` で起動・GPT・データのハッシュ一致・`Repair-Volume -Scan` NoErrorsFound・C: は FullyEncrypted (保護は中断のまま)・WinRE 有効・`--to mbr` の拒否 → 保護機能の削除・再作成。旧 System Reserved は基本データになり、UEFI での初回起動でドライブ文字 (D:) が付いた (`tests/vmware/mbr2gpt-test.ps1`) |
| パーティション/ディスクの消去 (`wipe`)、削除パーティションの復旧 (`recover`) | ✅ | — | — | 削除した NTFS を速い/deep スキャンで検出 (信頼度 high・ラベル) → 新 GUID で復旧 → ハッシュ + chkdsk。パーティションの `wipe --verify --trim` (VHDX で TRIM 実行)、ディスク全体の wipe でテーブルも消滅。消去範囲・検出・拒否ルールは PBT でも検証 |
| 4Kn ディスク | ✅ | — | — | |
| 起動時実行 (`move --preos`、データパーティション) | — | ✅ | — | 予約 → 再起動 → WinRE 由来のイメージで移動 → Windows に戻る。予約の取り消し (`--cancel`) で bootsequence も消える |
| 起動時実行 (`allocate --preos`) | — | ✅ | — | 実行中の WinRE を動かす計画は拒否。空き末尾に 2 つのパーティションを作り `--from` それ `--to Data` を予約 → 再起動 → イメージが shrink + 2 move + extend を 1 つのキューで実行 → 各パーティションの位置・長さ・ハッシュ・スキャンを確認 (`-Stage calloc`) |
| 起動時実行で C: 自体を移動 | — | ✅ | — | 移動した C: から Windows が起動し、ハッシュ・`Repair-Volume`・WinRE・BCD が正常 |
| 起動時実行の電源断と自動再開 | — | ✅ | — | コピー途中の電源断 → PreOS が自分を再武装していて自動で再開・完了。3 回続けた電源断で再武装が止まり、`--cancel` の拒否 → `--rearm` で完了。C: の移動中に 3 回続けて電源断 → 起動の既定の固定で 4 回目も PreOS → 完了 → 既定が元に戻る (`-Stage cfall`) |
| 休止中の Windows の下での起動時実行の拒否 (#99) | — | ✅ 偽の休止イメージ | — | 実験的。予約した Windows の `C:\hiberfil.sys` に `HIBR` で始まる偽イメージを置いて再起動 → PreOS は何も書かずに再起動 (キューのフォルダのファイル名・サイズ・時刻が不変、ログなし、bootsequence は消費、Data は動かない)、`preos --status` が「使われたが実行されていない」。Data の `hiberfil.sys` (別の Windows) でも同じ。偽イメージを消して `--rearm` → 完了・ハッシュ一致、ログに予約した Windows のシステム ボリュームを確かめた記録。予約後に移動先へパーティションを作ると、PreOS は何も動かさずに失敗し、そのパーティションと中身は無傷 (`-Stage hiber`)。VM が休止 (S4) をサポートしないため、実際の高速スタートアップのシャットダウンは未確認 |
| WinPE ブートメディア (`partmove media`) | ✅ | ✅ | — | VHDX は書いたファイルと BCD の中身、VMware はメディアだけで起動して partmove が動くこと |

## テストの種類

| 層 | 内容 | 実行 |
|---|---|---|
| モデル検査 | `spec/PartMove.tla` (partmove のアルゴリズム) を TLC で全状態探索。任意時点のクラッシュ、チャンク内セクタの任意順・部分書き込みを含む。不変条件 JournalSound / SourceIntact / MountableIsWhole / Done と終了性。マウントできるかはパーティションタイプではなく GPT が指す先頭セクタの NTFS ブートセクタで判定する (MOVING タイプだけでは Windows のマウントを止められない) | `java -cp tla2tools.jar tlc2.TLC -config spec/Right.cfg spec/PartMove.tla` (他に Left / Big / BigLeft / RightSmallChunk / LeftByLenMinus1。Bug* はわざと違反する設定。`pwsh -File spec/tlc.ps1` で全部) |
| モデル検査 (PreOS) | `spec/PreOS.tla`: PreOS セッション全体 (予約・取消・再武装・一度きりの bootsequence・PreOS の自己再武装と起動回数の上限・PreOS の各ステップ・任意時点の電源断・メディア起動)。各移動は PartMove.tla が示す性質 (src / moving / dst、ジャーナルから必ず完了) に抽象化。不変条件 NoOrphanMove (途中の移動には必ずそのジャーナルがある) / InOrder / ResultTrue と、予約したら移動が終わって Windows に戻る Completes。NoLoop (上限の起動以降は何も武装しない)。SysMoveSelfArm はメディアなしでも C: の移動が電源断 2 回から自力で完了することを示す。BugCancelOrphan (取消がジャーナルを消す)、BugSysMoveNoMedia (自己再武装なし・メディアなし)、BugSysMoveBootLimit (3 回続けて電源断)、BugSysMoveBootWindow (WinPE 起動中の電源断) はわざと違反する | `java -cp tla2tools.jar tlc2.TLC -config spec/PreOSSafe.cfg spec/PreOS.tla` (他に PreOSLive / PreOSDataLive。`spec/tlc.ps1` に含む) |
| モデル検査 (allocate) | `spec/Alloc.tla`: allocate の合成処理 (WinRE 無効化・縮小・移動・拡張・WinRE 有効化) を複合ジャーナルから任意時点の電源断後に再開。どのステップも「実行済みだがジャーナル未記録」で切れうるので、再実行が自分の結果を受け入れること (リサイズは目標サイズ、移動は目標位置、WinRE は /info が示す状態) を検査。不変条件 Sound / NoOrphan / NeverRefused / Covered と終了性。Bug* は各受け入れを外した版 | `java -cp tla2tools.jar tlc2.TLC -config spec/AllocSafe.cfg spec/Alloc.tla` (他に AllocLive / AllocMoveFirst。`spec/tlc.ps1` に含む) |
| モデル検査 (オフライン縮小、#13) | `spec/NtfsShrink.tla`: 移動できないファイルの先まで縮小するときの手順。使用中のクラスタを新しい末尾の内側へ動かし、ランリストと $Bitmap を書き換え、ボリュームを切り詰める。複数のランを持つレコード、MFT の中を動くレコード、$MFTMirr のあるレコード 0 (v1 は $MFT の最初のランも $MFTMirr も動かさない)、切り詰める $Bitmap のレコード、元は使用中だった場所に書く新しいバックアップ ブートセクタを含み、コピーの途中とレコード書き込みの途中を含む任意時点で電源断が起きる。不変条件 NoLoss / JournalSound / MountableIsWhole / DoneOK と終了性。手順: タイプを MOVING にして両方のブートセクタをマスク → extent ごとにコピー、今のレコードから作ったイメージをジャーナルに書いてからレコード (と $MFTMirr) を書き、$Bitmap を移して done → 最後に $Bitmap の切り詰め (これもイメージを先にジャーナルへ)、プライマリの大きさ、その写しの新しいバックアップ ブートセクタ、自己検証、マスクを外してから GPT。Bug* (TypeOnly / NoWal / StaleImage / NoMirror / BackupEarly / BackupStale / DoneEarly) は各部分を外すと違反し、ShrinkDefended は自己検証が DoneEarly の公開を止め、実行が完了か失敗停止に落ち着くことを示す | `java -cp tla2tools.jar tlc2.TLC -config spec/ShrinkSafe.cfg spec/NtfsShrink.tla` (`spec/tlc.ps1` に含む) |
| 反例確認 | チャンク > 距離 (`BugChunkTooBig.cfg`)、タイプ変更なし (`BugNoHide.cfg`) で TLC が違反を検出することを確認 | 同上 |
| ステートフル PBT | `tests/pbt.rs`: インメモリディスクに操作数ベースのクラッシュ注入 (破れた書き込み、GPT/ジャーナルは原子的に反映 or 未反映)。crash/resume/偽ジャーナル/再計画のランダム列の各ステップで TLA+ と同じ不変条件、最後に完走 (liveness) | `cargo test --release` |
| PBT | `tests/clone_pbt.rs`: GPT の生成→書き込み→両コピーの解析が元と一致、ヘッダ/エントリ 1 バイト破損の検出、小さすぎる宛先の拒否、ビットマップ→ラン変換が立っているビットを過不足なく覆う、NTFS ブートセクタ解析 (spc 全 256 値)、`copy_extents` が範囲外を書かない・書き込み化けを verify で検出、読むたびに変わるクラスタ (VSS ストアのモデル) を除外すれば verify が通り、除外しなければ失敗する | `cargo test --release` |
| PBT (`--grow-c`) | `tests/layout_pbt.rs`: ランダムな配置 (GPT スロット順 ≠ ディスク上の順、アライメント外れのパーティション含む) と宛先容量で、重なりなし・使用可能 LBA 内・ディスク上の順序/サイズ/GUID/属性を保持・C とそれより前は不動・後ろは同じ量 (アライメント単位の倍数で最大) だけ移動・同容量なら恒等・収まらない/C 不明/元が重なっている場合はエラーで拒否。GPT への書き込み→解析が計画と一致し他のバイトは不変。hidden sectors の書き換えが 0x1C..0x20 以外を変えない | `cargo test --release` |
| ユニット+PBT | `tests/confirm.rs`: 確認トークン (シリアル末尾 4 桁、シリアル無しなら容量) の導出と照合、非対話 stdin や不一致での拒否、`--yes`/`--log` の解析、ストレージデスクリプタと識別情報の表示、実行ログのレコードと時刻 | `cargo test --release` |
| ミューテーション | gpt/clone: 202 個中 caught 186、無限ループによる timeout 12、ビルド不能 4、**見逃し 0** | `cargo mutants --file src/gpt.rs --file src/clone.rs`、partmove 側は `--file src/engine.rs --file src/guid.rs` |
| VHDX (partmove) | `tests/vhdx-test.ps1`: 4 GB VHDX に `C | 回復 | D` を再現 → 縮小 → スライド → 拡張 → ハッシュ照合 + chkdsk。`-CrashTest` で途中 kill → resume。`-SectorSize 4096` で 4Kn VHDX 上でも同じテスト (512e と 4Kn の両方で確認済み) | 管理者 pwsh で `pwsh -File tests\vhdx-test.ps1 [-CrashTest] [-SectorSize 4096] [-Dir <作業フォルダ>]` (既定 `X:\disk-manage-testenv`。システムディスク以外に置く) |
| VHDX (ssdclone) | `tests/clone-vhdx-test.ps1`: partmove のテスト VHDX (マウント中、VSS 経由) を 5 GB の空 VHDX へ複製 → 元を外して複製をオンライン → 全ファイルのハッシュ照合 + chkdsk (512e → 512e と 4Kn → 4Kn で確認済み) | 管理者 pwsh で `pwsh -File tests\clone-vhdx-test.ps1 [-Dir <作業フォルダ>]` (vhdx-test と同じフォルダ) |
| VHDX (拒否) | `tests/refuse-vhdx-test.ps1`: MBR ディスク、512 ↔ 4Kn の複製、ダイナミックディスクを両ツールが `--apply` でも拒否し、ディスクが無傷 (ジャーナルも残さない) ことを確認 | 管理者 pwsh で `pwsh -File tests\refuse-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VHDX (allocate、空きあり) | `tests/alloc-gap-vhdx-test.ps1`: C、回復、空き 512 MiB、D の順に並べ、空きで足りる 256 MiB (回復だけ移動、D は無傷) と足りない 512 MiB (D を 256 MiB 縮小) の 2 回。計画の手順、配置、ハッシュ、chkdsk を確認 | 管理者 pwsh で `pwsh -File tests\alloc-gap-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VHDX (作成/削除/フォーマット) | `tests/partops-vhdx-test.ps1`: ESP/MSR/回復のある 4 GB VHDX で、作成 → NTFS フォーマット → ファイルのハッシュ照合 → exFAT へ再フォーマット → マウント中の削除、作成の `--json` 計画、`--fs none --no-letter`、`--type recovery --offset`、保護パーティションの拒否と `--force-system` での解除まで確認 | 管理者 pwsh で `pwsh -File tests\partops-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VHDX (属性) | `tests/attr-vhdx-test.ps1`: データ/MSR/回復/FAT32/アライメントずれの各パーティションを持つ VHDX で、`letter`/`label`/`set-type`/`set-attr`/`align-check` の dry run・適用・Windows 側からの読み戻し (Get-Partition / Get-Volume) と、保護パーティション・MOVING・不正ラベル・使用中文字・MBR・システムディスク・ジャーナル中の拒否を確認 | 管理者 pwsh で `pwsh -File tests\attr-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VHDX (MBR 属性) | `tests/mbr-attr-vhdx-test.ps1`: プライマリ ×2 + 拡張 + 論理の MBR VHDX で、`set-type` のタイプバイト書き換え (0x07 → 0x0B など) と `set-attr --active` の切り替え・プライマリ間の排他を Get-Partition (MbrType/IsActive) と diskpart detail で読み戻し。拡張コンテナ/論理への active、0x00/0x42/拡張タイプ、GPT ディスクでの `--active`、値が同じ場合の拒否を、ディスクが無傷のまま確認 | 管理者 pwsh で `pwsh -File tests\mbr-attr-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VHDX (resize) | `tests/resize-vhdx-test.ps1`: `[TC (R:)] [TREC 回復] [TD (S:)] [TFAT fat32]` の 4 GB VHDX で、TD・TC を縮小 → ハッシュ照合 + chkdsk → 拡張 → ハッシュ照合 + chkdsk。回復パーティション (TREC) は Windows が縮められない (SizeMin = SizeMax) ため拒否されることを確認。非 NTFS・MSR・直後に空きのない拡張・下限以下の縮小・MiB 揃いでないサイズ・フラグ不備の拒否を、ディスクが無傷のまま確認 | 管理者 pwsh で `pwsh -File tests\resize-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VHDX (縮小の妨げ) | `tests/shadows-vhdx-test.ps1`: NTFS VHDX のボリュームにシャドウ コピーを作り (Win32_ShadowCopy.Create)、`partmove shadows` が一覧に出すこと、下限より小さい `resize` が `blocker_shadow` 行 (`shadows_delete` アクション付き) で拒否されること、`--delete` の dry run では残り `--apply` で消えること、消した後は行が出ないことを確認。ページファイル・休止状態の行はホスト自体を変えるため VMware で確認する | 管理者 pwsh で `pwsh -File tests\shadows-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| ステートフル PBT (convert) | `tests/convert_pbt.rs`: ランダムな MBR ディスク (プライマリ + EBR チェーンの論理パーティション) と GPT ディスクで、各書き込み呼び出しの直後にクラッシュを注入 (セクタ単位の破れた書き込み)。どの時点で落ちても「MBR または GPT として読め、すべてのパーティションが範囲・内容ともに届く」ことを毎ステップ検査し、最後に 1 回の完走で変換が終わること (liveness) を確かめる | `cargo test --release` |
| VHDX (convert) | `tests/convert-vhdx-test.ps1`: プライマリ + 論理 ×2 の MBR VHDX にファイルとハッシュを記録 → `convert gpt` → ハッシュ照合 + chkdsk → `convert mbr` (並列 3 個 → 3 プライマリ) → ハッシュ照合 + chkdsk。さらに両方向の途中クラッシュ → 取り外し/再接続で読めることを確認 → 再実行で完了、システムディスクの拒否 | 管理者 pwsh で `pwsh -File tests\convert-vhdx-test.ps1 [-SectorSize 4096] [-Dir <作業フォルダ>]` |
| VMware (mbr2gpt) | `tests/vmware/mbr2gpt-test.ps1`: ホストで 32 GB の固定 VHD を MBR で作り (System Reserved 500 MB アクティブ + Windows + 回復 1 GB (0x27) + 末尾 8 MB の空き)、Windows 11 を DISM 展開して `bcdboot /f BIOS` + `bootsect /nt60 /mbr` で BIOS 起動にし (ホストのディスクに触れないよう、対象は接続した VHD の文字だけ)、VMware (BIOS、SATA) で起動。ゲストが C: を BitLocker (パスワード保護、TPM なし) で暗号化し、拒否 (`--allow-system-disk` なし、`--json --apply` で `--yes` なし、保護が有効な間の dry run / `--apply`) とそのたびにディスクが MBR のままであることを確認 → 保護を中断して dry run (`/validate` 成功) → `--apply --yes` → 事後検証 (位置・ESP・ハッシュ) → 電源断。ホストが VMX を `firmware = "efi"` に書き換えて起動し、ゲストがファームウェア UEFI・GPT・`{current}` が `winload.efi`・ハッシュ・`Repair-Volume -Scan`・WinRE・BitLocker の状態・`--to mbr` の拒否・保護機能の再作成を確認 | 管理者 pwsh で `pwsh -Command "& tests\vmware\mbr2gpt-test.ps1"` (約 90 分、`-Dir` 既定 `X:\Virtual Machines\mbr2gpt-test`)。変換は元に戻せないので、修正後の再実行は MBR のままのディスク (作り直すかビルド直後のコピー) で `-Stage payload,convert,uefi` |
| PBT (`copy`) | `tests/copy_pbt.rs`: first-fit 配置・`--offset`・サイズ規則 (小さい `--size` の拒否、大きい `--size` の grow フラグ)・拒否 (元=先、BitLocker、MOVING、MSR+`--letter`、空きなし)・新エントリが新 GUID + 元のタイプ/属性を持ち文字なしなら no_automount が立つ・ステップ列が「コピー → 検証 → GPT 書き込み」の順で、クラッシュが半途のパーティションを残さないこと (コミット点は GPT 書き込み 1 回) | `cargo test --release` |
| VHDX (`copy`) | `tests/copy-vhdx-test.ps1`: ファイル + ハッシュを持つ NTFS VHDX のパーティションを、2 台目の VHDX へ同サイズでコピー → マウントしてハッシュ照合 + chkdsk。次に `+1 GiB` の `--size` 付きでコピー → 新 GUID・拡張されたボリューム・ハッシュ照合 + chkdsk。拒否 (元=先・BitLocker なし確認) も確認 | 管理者 pwsh で `pwsh -File tests\copy-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VHDX (backup/restore) | `tests/backup-vhdx-test.ps1`: ファイル・ハッシュ・ADS・ジャンクションを持つ NTFS VHDX → 無圧縮と `--compress` のバックアップ → `image-info --verify` → 別 VHDX の空き領域へ `restore --new` (新 GUID・公開順・ハッシュ + chkdsk) → 大きい既存パーティションへの `restore --part` 上書き (GPT エントリ不変・NTFS が拡張・ハッシュ + chkdsk)。1 バイト破損したイメージと出力先 = 対象上が何も書かずに拒否されること、稼働中の C: は VSS 経由のドライランのみ (--apply はディスク 0 では絶対に実行しない) も確認 | 管理者 pwsh で `pwsh -File tests\backup-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| PBT (wipe/recover) | `tests/wipe_pbt.rs`: ゼロ埋めが指定範囲をちょうど覆い範囲外は一切書かない (書き込み記録で検査)、`--verify` が任意位置の非ゼロを検出、crash-after で途中停止、システムディスクはフラグの有無に関わらず拒否。`tests/recover_pbt.rs`: スキャン位置が速いパスでは MiB 境界のみ・deep では全セクタのみ空き範囲内、合成 NTFS/FAT32/exFAT (ブートセクタ・バックアップ・$MFT・ラベル) の検出と信頼度、ジオメトリ破損では high にならないこと、重なり・位置外れ・スロット満杯の拒否 | `cargo test --release` |
| VHDX (wipe/recover) | `tests/wipe-recover-vhdx-test.ps1`: NTFS ×2 とファイル/ハッシュの VHDX で、片方を delete → recover が検出 (速い/deep 両方、生きているパーティションの内側には候補なし) → `--apply --pick` で GPT エントリを新 GUID で再作成 → マウント → ハッシュ + chkdsk → もう片方を `wipe --verify --trim` → 範囲はゼロで復旧側は無傷 → 最後にディスク全体を wipe してテーブルも消滅 | 管理者 pwsh で `pwsh -File tests\wipe-recover-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VHDX (check) | `tests/check-vhdx-test.ps1`: NTFS の VHDX で、健全なボリュームの `check` が verdict `clean` (終了コード 0) を返すこと、`--surface` がパーティション全域を読んで bad 0 件で終わること、FAT32・文字なし NTFS・引数の組み合わせ (`--surface`+`--repair`、`--apply` 単独、`--repair --apply` で `--yes` なし) の拒否を確認 | 管理者 pwsh で `pwsh -File tests\check-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VHDX (fsconvert) | `tests/fsconvert-vhdx-test.ps1`: FAT32 + NTFS の VHDX にファイルとハッシュを置き、`fsconvert --to ntfs` の dry run が何も書かないこと、拒否 (NTFS 元・文字なし・`--to` 不備・`--yes` なし) を確認 → `--apply --yes` で FAT32 が NTFS に変換され、ラベル・全ファイルのハッシュ・chkdsk が無傷であることと、もう片方のパーティションが無傷であることを確認 | 管理者 pwsh で `pwsh -File tests\fsconvert-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VHDX (recluster) | `tests/recluster-vhdx-test.ps1`: NTFS 2 パーティションの VHDX にファイル・ハッシュ・ADS・ジャンクションを置き、拒否 (同一ボリュームの --stage・同じサイズ・使用中ファイル) を確認 → `recluster 4K→64K` と `64K→4K` の `--apply --yes`、`--crash-after` で中断 → `resume` で完走、fsutil のクラスタサイズ・ラベル・ハッシュ・ADS・ジャンクション・chkdsk が無傷であることを確認 | 管理者 pwsh で `pwsh -File tests\recluster-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VHDX (fsconvert NTFS→FAT32) | `tests/fsconvert-ntfs-vhdx-test.ps1`: NTFS 2 パーティションの VHDX にファイル・ハッシュ・ADS・ジャンクション・ハードリンク・圧縮ファイル・予約名・日本語名を置き、拒否 (4 GiB 超 sparse ファイルは --accept-loss でも、損失は --accept-loss なしで、使用中ファイル) を確認 → `--to fat32 --stage --accept-loss --apply --yes` を `--crash-after 2` で中断 → `resume` で完走、Get-Volume/fsutil で FAT32、ラベル・文字・全ハッシュ一致、ADS/ジャンクション/予約名は列挙どおり消失、chkdsk 無傷、GPT エントリ不変を確認 | 管理者 pwsh で `pwsh -File tests\fsconvert-ntfs-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VMware 起動 | `tests/vmware/boot-test.ps1`: ホストで Windows 11 を DISM 展開した 40 GB ディスク (ESP, MSR, C, 回復, Data) を VMware で起動。ゲスト自身が稼働中のシステムディスクを 48 GB の空ディスクへ `ssdclone` → 電源断 → 元ディスクを外して複製だけで起動 → ゲスト内でディスク GUID・パーティション配置・ファイルハッシュ (複製直前に書いた 64 MiB と、`FilesNotToSnapshot` に登録したファイルを含む)・`Repair-Volume -Scan`・WinRE・シャドウコピーが持ち込まれていないこと・複製上で VSS スナップショットが作れることを確認。複製の直後には `vssadmin list writers` で全ライターが Stable / No error であることを確認。`-GrowC` では `--grow-c` で複製し、C より後ろのパーティションがちょうど 8 GiB 後ろへ移ったこと、移動した NTFS の hidden sectors、WinRE (reagentc / ReAgent.xml / BCD)、回復パーティションの `Repair-Volume -Scan`、C を空きいっぱいまで拡張した後の `Repair-Volume -Scan` も確認 | 管理者 pwsh で `pwsh -File tests\vmware\boot-test.ps1`。ssdclone を直した後は Windows を作り直さず `pwsh -Command "& tests\vmware\boot-test.ps1 -Stage payload,clone,boot"` (`--grow-c` の確認は `-GrowC` を付ける。payload 段でゲストに伝わる) |
| PBT (PreOS) | `tests/preos_pbt.rs`: キューの実行をランダムな位置で電源断 → 再開する状態機械。どの時点でも書き込み範囲の外 (キューのあるパーティション含む) は不変、ジャーナルは常に署名付きで読めて同じキューに属し進捗がピース境界にある、パーティションは重ならず MOVING 以外は元の内容のまま、完了後は移動先に元の内容がある。改ざんしたキュー/ジャーナルはディスクに触れずに拒否。複合キュー (shrink + move + extend、allocate --preos と同じ形) も同じ状態機械でクラッシュ/再開を検証。ほかにキュー/ジャーナルの置き場 (`pick`) が書き込み範囲と重ならないこと、キューのテキスト形式の往復 | `cargo test --release` |
| VMware (PreOS) | `tests/vmware/preos-test.ps1`: DISM 展開した Windows 11 を VMware で起動し、ゲストが Data パーティションの `move --preos` を予約 → 再起動 → WinRE 由来のイメージが実行して Windows に戻る → 配置・ハッシュ・`preos --status`・成功後にイメージ (`preos.wim`) が消えていることを確認 (以降の完了でも毎回)。次に予約 → 再起動 → コピー途中でホストが電源を切る → PreOS が自分を再武装しているのでそのまま PreOS で再開して完了 (`boot 2/3: armed`)、ハッシュ照合 (PreOS 開始前に落ちた場合は `interrupted` → `--rearm`)。続いて予約 → PreOS の起動ごとにコピー中 (電源を入れ直した VM プロセスの読み込み量がイメージの読み込み分 `-KillReadGateMB` を超え、`-KillQuietSec` 秒ほぼ止まって (WinPE の起動中) から、さらに `-KillCopyMB` 読んだ時点で判定。コピーは各チャンクを読んでから書くので、読み込み量はゲストの進み具合に遅れない。VMware の書き込み量はゲストのコピーより 2-10 倍遅れて増えるため使わない) に 3 回電源を切る → 3 回目は再武装せず Windows が `interrupted` で起動 → `--cancel` の拒否 → `--rearm` (回数が 1 から) → 完了・ハッシュ照合。予約 → `--cancel` で bootsequence も消えることを確認。`allocate --preos` は、実行中の WinRE を動かす計画の拒否を確認したあと、空き末尾に 2 つのパーティション (StagE/StagF) を作って `--from StagF --to Data` を予約 → 再起動 → イメージが shrink + 2 move + extend を 1 つのキューで実行 → 各パーティションの位置・長さ・ファイルハッシュ・`Repair-Volume -Scan` を確認 (`-Stage calloc`)。最後に稼働中の C: 自体を扱う: C: にファイルを書き、512 MiB オンライン縮小 → C: の `+256M` 移動を予約 → 再起動 → 移動した C: から Windows が起動し、位置・ハッシュ・`Repair-Volume -Scan`・WinRE (Enabled)・BCD (`partition=C:`) を確認、後ろの空きへ拡張して再スキャン。続いて C: の移動をもう一度予約し (イメージは C: の外)、PreOS の起動ごとにコピー中に 3 回電源を切る → 3 回目は再武装しないが、固定した起動の既定で 4 回目も PreOS → 完了 → 既定が元に戻ることを確認 (`cfall`)。`-Stage hiber` (#99) は、予約した Windows の C: と Data に順に偽の休止イメージ (`HIBR`) を置いて再起動し、PreOS が何も書かずに戻ること (キューのフォルダ・ログ・Data の位置が不変) → 消して `--rearm` → 完了。VM が休止できるなら高速スタートアップを有効にしてシャットダウン (`shutdown /s /hybrid`) → ホストが電源を入れる → 再開した Windows (Kernel-Boot 27 の起動種別 0x1) で何も書かれていないことを確認 → 再起動で完了。最後に予約後の移動先へパーティションを作り、PreOS が何も動かさずに失敗することを確認する。ホストのメモリ不足で途中で止められないよう、`cargo mutants` や別の VM が動いている間、または空きメモリが `-MemMB` + 2 GB に満たないときは開始せず、実行中の空きメモリの最低値をログに出す。データファイルは位置から再計算できる内容 (`preos-data.cs`) で、不一致なら壊れたセクタとその由来を表示 | 管理者 pwsh で `pwsh -File tests\vmware\preos-test.ps1`。修正後は `pwsh -Command "& tests\vmware\preos-test.ps1 -Stage payload,queue-run,crash,bootlimit,cancel,cmove,cfall"` (payload は指定した最初の段からやり直す。C: だけなら `-Stage payload,cmove`。`-KillAfterSec` で電源断の時刻、`-MemMB` で VM のメモリを調整) |
| PBT (media) | `tests/media_pbt.rs`: ランダムなボリューム/フォルダの条件で、拒否されるはずの対象 (非 FAT32・システムディスク上・キュー保持・空き不足・既存ファイル) に計画が立たないこと、計画の書き込み先が常に 4 つのメディアパスとその `.tmp` に収まること、生成するすべての bcdedit 引数列が `/store <一時パス>` で始まり `{current}`/`{default}` を含まないこと、PreOS の注入セットがリファクタ後もバイト単位で不変なことを確認 | `cargo test --release` |
| VHDX (media) | `tests/media-vhdx-test.ps1`: FAT32 ボリュームの 2 GB VHDX に `media --to` → 4 ファイルと BCD の中身 (`bcdedit /store ... /enum all` に ramdisk エントリ) を確認 → NTFS・小さすぎるボリューム・既存ファイルあり (`--overwrite` なし) の拒否 → `--dir` の作成と拒否まで確認 | 管理者 pwsh で `pwsh -File tests\media-vhdx-test.ps1 [-Dir <作業フォルダ>]` |
| VMware (media) | `tests/vmware/media-test.ps1`: メディアを書いた VHD を UEFI VM の唯一のブートディスクにして起動 → WinPE のシェルが起動し、イメージ内で `partmove disks` / `partmove list 0` / ssdclone が PATH から動くことを確認 (メディアは `PARTMOVE_MEDIA_TEST_HOOK=1` で作り、起動時にメディア上の `media-test.cmd` が結果を `media-test.log` に書いて電源を切る。WinRE にはシリアルポートのドライバーがないため。ホストは停止後に VHD を読み取り専用でつないで確認) (注入される exe は静的 CRT ビルド。スクリプトが `target\guest` に作る) | 管理者 pwsh で `pwsh -File tests\vmware\media-test.ps1` (`-Stage media,boot` で分けられる) |
| VSS (ホスト) | `examples/vss_probe.rs`: 指定したボリュームを 1 つのスナップショットセットに入れ、ライターの状態を表示し、スナップショットデバイスからビットマップとブートセクタを読む (ライブのボリュームと比較)。`--file` でそのファイルがスナップショットにあるか、`--autorecovery` で自動回復ありの場合と比べられる。`--hold` 中に強制終了すれば、VSS がスナップショットを消すことを確認できる | 管理者で `cargo run --release --example vss_probe -- X: [<ボリューム>...] [--autorecovery] [--file <パス>] [--hold <秒>]` |

`src/win.rs` と `src/vss.rs` (Win32 / COM 呼び出し) は VHDX / VMware / ホストの VSS テストでのみ検証している。

## 結果の記録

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

システムディスクの GPT 変換 (2026-11-03, `tests/vmware/mbr2gpt-test.ps1`, Windows 11 Enterprise 評価版 26300): PASS。
BIOS 起動の 32 GiB の MBR ディスク (`System Reserved 500 MiB (アクティブ) | C: | 回復 1 GiB (0x27)`、SATA) で、
C: を BitLocker (パスワード保護) で暗号化した状態から始めた。`--allow-system-disk` なし、`--json --apply` で
`--yes` なし、保護が有効な間の dry run と `--apply` はいずれも拒否され、ディスクは MBR のまま。保護を中断すると
dry run は警告 (BitLocker 中断中・高速スタートアップ・ファームウェア切替) つきで通り、`mbr2gpt /validate` も成功。
`--apply --yes` で mbr2gpt は 23 秒で完了し、partmove の読み直しで C: がちょうど 100 MiB (104,857,600 バイト) 縮み、
その直後に ESP、3 つのパーティションの開始位置は不変、回復は回復タイプ + 属性のまま、を確認。VMX を
`firmware = "efi"` に書き換えて起動すると `{current}` は `winload.efi`、テストデータのハッシュ一致、
`Repair-Volume -Scan` は NoErrorsFound、C: は FullyEncrypted (保護は中断のまま)、WinRE は新しい番号 (partition4)
で有効、`--to mbr` は拒否。保護機能を削除・再作成 (パスワード + 回復パスワード) できた。旧 System Reserved は
基本データになり、UEFI での初回起動でドライブ文字 D: が付いた (案内どおり `partmove letter` で外せる)。

予約バックアップ (2026-11-04, `tests/vmware/schedule-test.ps1`, Windows 11 Enterprise 評価版 26300): PASS。
ゲストのスクリプトは SYSTEM で動く。インストール外の exe からの `add`、ソースのパーティション上・Users が
変更できる既存フォルダ・ジャンクションを保存先にした `add` は拒否され、何も作られなかった。Program Files の
exe からの `add` で、タスク (SYSTEM、IgnoreNew) と、SYSTEM/Administrators 限定・所有者 BA の保存先ができた。
タスクは予定の分に SYSTEM で起動して全量 (1.6 GB) を書き、`/Run` で増分、次の `/Run` で新しい全量と古い
チェーンの削除。関係ないファイル・壊れたファイル・Users が書ける有効なイメージは残った。`restore --new` の
ハッシュは一致し、前方一致する別定義 `data-x` とはぶつからなかった。定義置き場や保存先に Users の書き込み権限を
与えると、実行は理由つきで拒否された。保存先を VHD (V:) にした定義では、その VHD のバイト単位の複製 (同じ
ボリューム GUID で V: に出てくる) で鍵を差し替えたもの・鍵を消したもの、同じ V: に来た別のボリュームの
いずれも、何も書かずに拒否された。

実機 (2026-10-26): 完了。SATA SSD 480 GB のシステムディスク (UEFI, GPT,
`MSR | EFI | C: Win11 | 回復 | D: | 回復`) で、稼働中の Windows 11 から GUI の「C: を広げる」で D: → C: へ
19 GiB を移した。
1. D: にページファイルがあり事前チェックが止めたので、GUI の「ページファイルを移す」→ 再起動で C: へ移した。
2. v0.3.2 の実行は、D: (162 GiB) と回復パーティションの移動 (約 27 分) まで終えたところで、WinRE の
   再有効化に失敗して止まった (上記の不具合)。この時点でデータと起動には影響なし。WinRE は無効、
   C: の後ろに 19 GiB の未割り当てが残った。
3. v0.3.3 を入れて GUI の「再開」で残り 2 手順を 22 秒で完了。C: 263.5 → 282.5 GiB (GUI の表示は
   10 進の GB なので 283 → 303 GB)。WinRE は移動先の回復パーティションで有効、System32 側のイメージは
   削除済み、ジャーナルも消えた。
4. 続けて v0.3.3 の CLI (`partmove allocate 0 --from 5 --to 3 --size 20G --allow-system-disk --apply`) で
   さらに 20 GiB を移した。1712 秒で完了。C: 282.5 → 302.5 GiB、D: 162.4 → 142.4 GiB、WinRE は移動先で有効、
   `Repair-Volume -Scan` は C:, D: とも NoErrorsFound。ログは「利用例: コマンドラインで…」に掲載。
5. 2 回の移動で D: は元の位置から 39 GiB 後ろへずれたが、ブートメニューから D: の Windows 7 がそのまま
   起動した。BCD はパーティションを GUID で指しており、partmove は GUID を変えずに移動するため、修正は不要。

実機 USB (2026-10-26): PASS。USB カードリーダー (Generic- Multi-Card、リムーバブル) の 32 GB SDHC カード。
1. MBR のままのカードへの `move` と HDD (X:) への `allocate` は「MBR disks are not supported」、カードを
   `ssdclone` の宛先にすると「wipe it first」で拒否し、何も書かないことを確認。
2. `diskpart` の `clean` + `convert gpt` (リムーバブルでは `Clear-Disk` / `Set-Disk` が Not Supported) のあと、
   `TC 8 GiB | 回復タイプ 600 MiB | (空き 2 GiB) | TD 12 GiB` を作り、ランダムなファイル 278 個を書いてハッシュを記録。
3. `partmove move 2 3 --by +2G --apply`: 2769 秒 (約 4.4 MiB/s、カードの書き込み速度)。ハッシュ 278/278 一致、chkdsk 異常なし。
4. `partmove allocate 2 --from 3 --to 1 --size 1G --apply` (TD 縮小 → TD と回復を右へ → TC 拡張): 2553 秒。
   ハッシュ 278/278 一致、chkdsk 異常なし、TC 8 → 9 GiB、TD 12 → 11 GiB。
5. リムーバブルメディアには VSS が使えないため、`Repair-Volume -Scan` は「A snapshot error occurred」で失敗する。
   検証は読み取り専用の `chkdsk` で行った。
6. `ssdclone clone <VHDX> 2 --apply` (4 GiB の `MSR | C | 回復 | D` をマウントしたまま VSS 経由でカードへ): 125 秒、
   読み戻し照合込み。元を外したあともカードは OfflineReason=Collision のまま残り、`diskpart` の `online disk` は
   リムーバブルで失敗したが `Set-Disk -IsOffline $false` でオンラインにできた。ハッシュ一致、3 ボリュームとも chkdsk 異常なし。
   `--grow-c` は複製元が稼働中の Windows でないと拒否する (仕様どおり、何も書かない)。
7. 最後にカードを元の状態 (MBR、NTFS 1 つ) に戻した。
この検証で見つけた改善点: 既存の空きを使わずにスライドする (#30)、空き領域までコピーする (#31)、
2 つ目以降の移動で転送速度の表示が低すぎる (#32 で修正)。

VMware テストの前提: VMware Workstation 15.5 以降 (Hyper-V 有効のホストでは WHP 経由で動く)、
Windows 11 評価版 ISO (`-Iso`)、`-Dir` (既定 `X:\Virtual Machines\ssdclone-test`) に約 60 GB。
Windows 11 の TPM/セキュアブート要件は DISM 展開なので問われない。

CI (GitHub Actions) は廃止した (#59)。チェックとリリースは手元で 1 コマンドずつ:
- `pwsh -File scripts\check.ps1`: マージ前のチェック。本体と GUI の `cargo test --release` と
  `cargo clippy` (警告ゼロ)、TLC による全設定の検査。Bug* の設定は終了コードではなく、狙った不変条件
  (SourceIntact / MountableIsWhole など) の違反が出ることを確認する。最後に結果の表を出す
- `pwsh -File scripts\release.ps1 [-Publish -Notes <notes.md>]`: origin/main を一時フォルダの
  クリーンなワークツリーでビルドする。check.ps1、静的 CRT でのビルド、実行時 DLL の確認、zip、
  インストーラー、SHA256SUMS.txt、更新確認用の署名付き `release-manifest-v2.txt` / `.sig`。`-Publish` で
  リリース番号 (`gui/update-signing/release-sequence.txt`) が公開済みの最新より大きいことを確かめてから
  タグを打ち、GitHub のリリースを下書きで作って、全ファイルが揃ってから Latest として公開する
- `pwsh -File scripts\update-key.ps1 -New | -Show | -Export <file> | -Import <file>` (`-Standby` で予備鍵):
  更新情報の署名鍵 (ECDSA P-256。署名に使う active と、失ったときのための standby)。秘密鍵は DPAPI で保護して
  `%LOCALAPPDATA%\disk-manage-release\` に置き、リポジトリには入れない。公開鍵は
  `gui/update-signing/public-keys-v1.txt` に置いて GUI に組み込む。両方の鍵について `-Export` で
  パスワード付きのバックアップを取っておくこと

VHDX / VMware のテストは管理者権限と仮想ディスクが要るので、check.ps1 には入れていない。

# 構成

```
src/
  lib.rs, engine.rs, guid.rs   partmove の中核 (Win32 非依存。インメモリディスクでテスト)
  gpt.rs, clone.rs             GPT の解析/生成、NTFS ビットマップ→範囲、範囲コピー + verify
  ntfs.rs                      ロック・マウント解除後の raw セクタから NTFS $Bitmap を読む (Win32 非依存)
  ntfsmap.rs                   NTFS 全体マップと整合・静止状態の検査 (Win32 非依存)
  shrink.rs                    オフライン NTFS 縮小の移動計画 (Win32 非依存)
  shrinkrun.rs                 オフライン NTFS 縮小の実行エンジン (Win32 非依存)
  layout.rs                    ssdclone --grow-c の配置計画、NTFS hidden sectors の書き換え
  support.rs                   対象ディスクの判定 (ベーシック GPT のみ、複製は同じセクタサイズ。Win32 非依存)
  bitlocker.rs                 BitLocker ボリュームの判定、拒否時に表示する手順
  confirm.rs, runlog.rs        --apply 前の宛先確認プロンプトと実行ログ
  deadline.rs                  応答しない処理を打ち切る時間制限 (Win32 非依存)
  diag.rs                      diag バンドルの内容と伏せ字 (Win32 非依存)
  lang.rs                      表示言語 (ja/en) の選択 (Win32 非依存)
  win.rs                       Win32 (ディスク/ボリューム IOCTL、特権)
  vss.rs                       VSS リクエスター (IVssBackupComponents: スナップショットセット、ライター)
  alloc.rs                     partmove allocate の複合ステップ計画・ジャーナル・再開
  preos.rs                     PreOS の署名付きキュー・結果・再武装・複合実行 (Win32 非依存)
  media.rs                     WinPE メディアのファイル構成・拒否規則・bcdedit/oscdimg 引数 (Win32 非依存)
  partops.rs                   create/delete/format の計画 (空き領域検索・GPT エントリ・保護拒否。Win32 非依存)
  copy.rs                      copy の計画 (配置・サイズ規則・拒否・照合後の GPT 公開。Win32 非依存)
  recover.rs                   削除パーティション候補の検出・検証・復旧チェック (Win32 非依存)
  wipe.rs                      wipe のゼロ埋め・読み戻し照合・ディスク全体の拒否 (Win32 非依存)
  check.rs                     check の拒否ルール・終了コード・読み取り専用の表面検査 (Win32 非依存)
  fmove.rs                     split/merge のファイル移動 (コピー → SHA-256 照合 → 正式名 → 元を削除。Win32 非依存)
  splitmerge.rs                split/merge の計画・ジャーナル・手順の実行と再開 (Win32 非依存)
  recluster.rs                 recluster の退避・再フォーマット・復帰計画 (Win32 非依存)
  fsconvert.rs                 fsconvert の変換計画・損失分類・拒否規則 (Win32 非依存)
  image.rs                     .pmimg 形式・検証・増分チェーン・復元計画 (Win32 非依存)
  schedule.rs                  schedule の定義・タスク XML・チェーン構築と保持 (Win32 非依存)
  winfs.rs                     fmove の Win32 側 (BackupRead/BackupWrite、リンク、使用中ファイルの検出)
  resize.rs                    resize の計画 (方向・拡張上限・各種拒否。Win32 非依存)
  blockers.rs                  オンライン縮小を妨げる要因の診断と対処の提示 (Win32 非依存)
  convert.rs                   MBR ⇔ GPT 変換の解析 (EBR チェーン含む)・タイプ対応・拒否規則・クラッシュ安全な書き込み順 (Win32 非依存)
  sysconvert.rs                システムディスク MBR→GPT の事前検査と事後検証 (mbr2gpt 経由。Win32 非依存)
  fmt.rs                       fmifs.dll FormatEx のバインド (フォーマット処理本体。format.com/diskpart は使わない)
  attr.rs                      letter/label/set-type/set-attr/align-check の検証と拒否ルール (Win32 非依存)
  json.rs                      --json のイベント出力 (docs/json-protocol.md)
  pagefile.rs                  ページファイル設定 (PagingFiles) の判定と partmove pagefile --off の変更内容
  main.rs                      partmove CLI
  bin/ssdclone.rs              ssdclone CLI
gui/                           disk-manage-gui (Tauri v2。gui/ui/ は素の HTML/CSS/JS、CLI を --json で呼ぶ)
  src/update.rs                新しいバージョンの確認 (署名付きマニフェストの取得・CNG での署名検証・比較。通知のみ)
  update-signing/              更新情報の公開鍵 (public-keys-v1.txt) とリリース番号 (release-sequence.txt)。GUI に組み込まれる
installer/                     Inno Setup のインストーラー (setup.iss、ウィザード画像)。scripts/build-installer.ps1 でビルド
examples/vss_probe.rs          VSS リクエスターのホスト確認用
spec/                          TLA+ 仕様と TLC 設定
tests/                         PBT (Rust) と VHDX / VMware の結合テスト (PowerShell)
```

# コントリビューション歓迎

バグ報告・機能の要望・プルリクエストを歓迎します。日本語でも英語でも構いません。

- **バグ報告:** [Issues](../../issues) へ。管理者の PowerShell で `partmove diag` を実行
  (GUI ならログ画面の「診断ファイルを作る」) してできた zip を添えてもらえると原因を追いやすくなります
  (シリアル番号・ユーザー名・コンピューター名は伏せ字済み。中身は上記「診断情報」)。
  GUI ならスクリーンショットも。
- **実機での結果:** 物理ディスクでの実績がまだ少ないので、成功・失敗どちらの報告も助かります
  (ディスクの種類、パーティションの並び、使った機能、所要時間)。
- **プルリクエスト:** 小さな修正はそのまま、大きな変更は先に Issue で方針を相談してください。
  `cargo test --release` が通ること、ディスクに書き込む処理を変えたら VHDX / VMware のテスト
  (上記「検証」) で確かめたことを書き添えてください。
- **手伝ってほしいこと:** 「まだできないこと」に挙げた機能 (移動・allocate 以外の起動時実行など)、
  BIOS/MBR の実機でのシステムディスクの GPT 変換 (`convert --allow-system-disk`) の報告、
  コード署名 ([#8](../../issues/8))、
  Windows 10・NVMe (RST / VMD)・4Kn の物理ディスクでの検証、英語版の README ([README.en.md](README.en.md)、この文書の英訳) と
  英語 UI の文言の改善。

# ライセンス

次のいずれかを選んで利用できます。

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) または <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT License ([LICENSE-MIT](LICENSE-MIT) または <https://opensource.org/licenses/MIT>)

明示的に別段の表明をしない限り、あなたが本プロジェクトへの取り込みを意図して提出したコントリビューションは、
Apache-2.0 ライセンスの定義に従い、追加の条項や条件なしに上記のデュアルライセンスで提供されるものとします。
