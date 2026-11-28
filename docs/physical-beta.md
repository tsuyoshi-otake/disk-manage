# 実機ベータ: 起動時実行 (PreOS) と WinPE メディアの実機検証 (#57)

English: [physical-beta.en.md](physical-beta.en.md)

#1 (partmove / ssdclone の物理ディスク検証) の続き。起動時実行 (`move --preos`
と `allocate --preos`) と `partmove media` の WinPE ブートメディアを、
VMware では出ない差 (メーカー独自ファームウェア、Secure Boot、OEM 回復
パーティション、NVMe / Intel RST・VMD) のある実機で確かめる。

## 目的と完了条件

失敗しても困らない PC を含め 10 台程度で、下記「各台の試験手順」の全項目が
通ること。見つかった問題は再現手順とログを添えて個別の Issue にする。

## 対象機の選び方

- **必須**: 中身が消えてもよい PC が 1 台以上 (最悪ケースは OS ごと再インストール)。
- **推奨**: 使い回し・検証用の PC を優先。メイン機は最後に回す。
- BIOS/MBR 起動・ARM64・Windows 10 未満は対象外 (UEFI・x64 専用)。

## 試験の組み合わせ表

各台について次の属性を記録する。全組み合わせを網羅しようとせず、
「VM と違いが出そうな軸」をまんべんなく取る。

| 軸 | 値 | 確認の理由 |
|---|---|---|
| メーカー | 自作 / DELL / HP / Lenovo / NEC 他 | ファームウェア差 (bootsequence の扱い、起動項目の並び替え) |
| UEFI | 版・Secure Boot 有無 | メディアは Microsoft 署名の `bootmgfw.efi` を使うので Secure Boot 有効のまま起動するはず。BIOS 系バグ (bootsequence 無視) は実機でしか出ない |
| ディスク接続 | SATA AHCI / NVMe / Intel RST・VMD | WinPE (WinRE 由来) にその接続のドライバがあるか。VMD は取りこぼしの多い代表的ケース: ディスクが見えなければ Windows 用ドライバをメディアに積む手順が要る。RST/VMD の基本 GPT ディスクはツール側の拒否対象ではないので、列挙・実行が成功すること自体が確認項目 (失敗しても機種差の記録になる) |
| WinRE の置き場所 | Windows Setup 由来の回復パーティション / OEM 回復 / `reagentc /info` が Disabled | PreOS イメージの置き場所の選択が変わる。OEM イメージは古い・カスタム版がある。Disabled でも `C:\Windows\System32\Recovery\Winre.wim` があればそこから staging される — そのファイルも無い場合だけ ADK 手順の案内が出るはず |
| Windows | 10 / 11、エディション、バージョン | BCD・reagentc の世代差 |
| 起動ドライブ | 内蔵 SSD 直付 / USB / eMMC | 外付け経路は PreOS の列挙で別扱いになる可能性 |
| BitLocker | なし / TPM / パスワード | 暗号化 C: の起動時実行は保護の一時停止が前提 (手順 B)。TPM 実機でしか出ないシール差がある |
| 記憶域構成 | ベーシック GPT のみ | MBR・LDM・Storage Spaces は拒否されるはず — 拒否の出方も記録する |

組み合わせの例 (10 台):
SATA+SB なしの自作 (Win10)、NVMe+SB の DELL (Win11, TPM-BDE)、NVMe+SB の Lenovo
(Win11)、VMD モードの HP (Win11)、OEM 回復の NEC (Win11)、USB SSD 起動、
WinRE Disabled の 1 台、パスワード保護 BDE の 1 台、残り手持ちの多様な 2 台。

## 事前準備 (全台共通)

1. **フルバックアップ**。ディスク全体をイメージで取ること (Windows バックアップ、
   Macrium Reflect 等)。`partmove backup` は 1 NTFS パーティションの使用領域だけを
   保存するもので、GPT・ESP・MSR・回復パーティションを含む全ディスクの復元には
   **使えない**。C: を破壊しうる試験の前に、ベアメタル復元の手順まで確認しておく。
2. **BitLocker の回復キーを控える**。`manage-bde -protectors -get C:` (他の
   ボリュームも)。印刷または別の機器へ — テスト中の PC 自身には残さない。
3. **回復ドライブ / インストールメディア** を用意 (最悪ケースの再インストール用)。
4. **WinPE メディアを作る**: FAT32 の USB メモリを自分でフォーマットし、
   `partmove media --to E: --apply`。C: を動かす試験の前に必ず作る
   (README「C: を動かす前に」)。
5. **PreOS イメージ用の空き**: 回復パーティションは winre.wim ぎりぎりの
   ことが多い。データパーティションに 1 GB 程度の空きを確保しておく
   (`no room for the PreOS image outside` の警告が出たらその対処)。
6. ツール一式を USB へ: `partmove.exe`、`ssdclone.exe` (検証するビルド)、
   この手順書、ハッシュ記録用スクリプト。
7. **記録シート**: 台ごとの組み合わせ表 + 各手順の結果欄を用意する。

## コマンドに入れる値の決め方 (毎回やる)

- 手順中の `<disk>` は実際のディスク番号に読み替える。
  `Get-Partition -DriveLetter C` (や D) で対象ボリュームの DiskNumber を取り、
  `Get-Disk` でモデル・接続方式を確認してから使う。USB 起動・複数コントローラの
  台では Windows が入っているディスクが 0 とは限らない。WinPE 内でも同様に
  `partmove disks` の一覧から中身で選ぶ。
- 単一ディスクの一般的な PC では対象ディスクが稼働中 Windows のディスクなので、
  move/resize/allocate には `--allow-system-disk` が要る (つけ忘れると計画の
  前に拒否される — その確認も記録)。
- ハッシュ記録: `Get-ChildItem <dir> -Recurse -File | Get-FileHash` を CSV に
  書いて別媒体へ。

## 各台の試験手順

各手順の実行前後で `partmove preos --status` とレイアウト
(`partmove list <disk>` / `Get-Partition`) を記録する。

### A. データパーティションの起動時実行

1. データパーティション (D: など) に検証用ファイルを置き、ハッシュを控える。
2. **対象パーティションの直後に 256 MiB 以上の連続した空き**を作る
   (`+256M` の移動先は現在位置のすぐ後ろなので、直後に別パーティションが
   あると計画時に拒否される)。無ければ `resize` で対象か後続を先に縮める。
3. `partmove move <disk> <N> --by +256M --preos --apply --allow-system-disk` で
   予約 → **再起動** (シャットダウンではなく。
   高速スタートアップが有効だとシャットダウンは休止し、PreOS は何も書かない)。
4. 戻ってきたら `preos --status` で結果を確認、位置とハッシュを照合、
   `Repair-Volume -DriveLetter D -Scan` が NoErrorsFound。
5. 予約だけして `preos --cancel` → bootsequence が消えることも確かめる。

### B. C: の起動時実行 (WinPE メディアを挿した状態で)

1. C: に検証用ファイル + ハッシュ。
2. **C: の直後に空きを作る**: たいていの OEM レイアウトでは C: の直後に
   回復などのパーティションがあるので、そのままでは `+256M` に宛先が無い。
   `partmove resize <disk> <C> --by -512M --apply --allow-system-disk` で
   512 MiB 縮めて直後に空きを作る (VMware の手順と同じ下ごしらえ)。
3. BitLocker がある台:
   - `manage-bde -protectors -disable C: -RebootCount 2` で保護を一時停止
     (有効なままだと予約時に拒否されて案内が出る — その確認も記録)。
   - **休止状態を切る**: `partmove hibernate --off --apply`。
     暗号化されたシステムボリュームの休止状態は PreOS 側で読めないため、
     このままでは予約時に拒否される。試験が全部終わったら
     管理者権限で `powercfg /h on` を実行して戻す。
4. `partmove move <disk> <Cの番号> --by +256M --preos --apply --allow-system-disk`。
5. 再起動 → 移動した C: から Windows が起動 → 位置・ハッシュ・
   `Repair-Volume`・`reagentc /info` (WinRE 有効のまま)・
   `bcdedit /enum {current}` (partition=C:) を確認。
6. 直後に残った空きへ `partmove resize <disk> <C> --by "+256M" --apply --allow-system-disk`
   で拡張して再スキャン (伸びた領域の NTFS が正しいか)。

### C. 実行中の電源断 → 自動再開

コピーが始まるよう、数 GB のファイルを含む移動にする。

1. **データパーティションの場合**: PreOS がコピー中に電源ボタン長押し。
   再投入すると PreOS が自分を再武装しているので (`run.log` に `armed`)、
   そのまま続きから実行して完了するはず。3 回続けて切ると 3 回目は
   再武装せず Windows が `interrupted` で起動 → 移動中なので `--cancel`
   は拒否 → `--rearm` で完走。
2. **C: の場合**: 途中の C: からは Windows が起動できないため、
   「3 回目に Windows に落ちて `--rearm`」の道は無い。C: の移動中は
   `{bootmgr}` の既定が PreOS 側に固定されているので、回数の上限を越えても
   電源を入れれば PreOS に戻り、そこから完走する (固定は完了時に解除される。
   `bcdedit` で元に戻ったことを確認)。固定に失敗していた場合
   (`run.log` に `not pinning`) は WinPE メディアから `partmove preos-run` で
   続きを実行する — メディアを挿した状態で試すこと。
3. どちらでも、戻ってきたら位置・ハッシュを照合する。

### D. メディアからの起動と `preos-run`

1. 先にデータパーティションの小さな移動を予約しておき、**再起動はしない**
   (キューを残した状態にする)。
2. ファームウェアのブートメニューで作った USB メモリを選んで起動
   (Secure Boot は有効のまま — `bootmgfw.efi` が Microsoft 署名のはず)。
3. WinPE のコマンドプロンプトで `partmove disks`、`partmove list <disk>` が
   動くこと (接続方式のドライバ確認を兼ねる: ディスクが見えなければ記録)。
4. `partmove preos-run` で予約しておいたキューを実行 → 完了を確認。
   これが今回の試験の本丸 (Windows が起動しないときの戻し方)。

### E. `allocate --preos` (任意の台で)

1. 末尾の空きに 2 つの小さな NTFS パーティション (StagE/StagF など) を作る。
2. `partmove allocate <disk> --from <StagF> --to <Data> --size <n> --preos --apply`
   で予約 (ドナーの shrink は予約時にホスト上でオンライン実行される) → 再起動 →
   イメージが 2 move + extend を 1 キューで実行。
3. 各パーティションの位置・長さ・ファイルハッシュ・`Repair-Volume` を確認。

### F. (#1 引き継ぎ、任意の台で)

- **partmove**: 移動中に USB ケース経由のソースを抜く / 電源断 →
  挿し直して `partmove resume --journal <journal> --apply` → 完走・データ一致。
- **ssdclone**: 実機のシステムディスク → USB ケースの SSD へ複製 →
  入れ替えて起動 (フルバックアップ済み・持ち主の同意の上で)。
  宛先ディスクにパーティションが残っていると拒否されるので、先に
  `Get-Disk` で宛先を確認した上で `diskpart` の `select disk` → `clean` を
  実行する (中身は全て消える — 宛先の選定ミスに注意)。
- **ssdclone**: SATA → NVMe など接続方式が変わる入れ替えで起動するか。
- **データディスクの複製後**: 宛先が `OfflineReason=Collision` のまま残る件、
  `Set-Disk -IsOffline $false` の案内が出るか確認。

## 失敗時の対応 (迷ったときの早見)

| 状況 | まずやること |
|---|---|
| 再起動後も Windows が普通に起動し、何も起きない | `preos --status`。「使われたが実行されていない」なら休止状態の拒否: 高速スタートアップを切るか「再起動」でやり直し → `--rearm` |
| `interrupted` / 途中で失敗 | `preos --status` の理由を読む。直せるなら直して `--rearm`。移動中は `--cancel` できない |
| Windows が起動しない (C: の移動の途中) | メディアから起動 → `partmove preos-run` で続き。`not pinning` が run.log にあればメディア必須 |
| `preos-run` でディスクが見えない | その接続のドライバが WinRE に無い (VMD など)。Windows 用 inf をメディアに足して再挑戦するか、ドライバ不足として Issue へ |
| メディア自体が起動しない | Secure Boot を切って再試行 (起動できたらファームウェア差として記録)。それでも駄目なら ISO 版を別ツールで焼く |
| レイアウトが予約時と違うと拒否された | 予約後にパーティション構成が変わった証拠。`--cancel` して計画し直す (安全側の拒否) |

## ログの回収

各台・各手順ごとに次を保存 (台の識別子だけ付ける):

- `%ProgramData%\disk-manage\logs\partmove.log` (ホスト側)
- PreOS キュー上の `run.log` (ESP など `\disk-manage\preos\run.log` —
  `partmove diag` でまとめて取れる)
- `partmove diag --out <zip>` を失敗時・成功時の両方で (BCD・キュー・
  レイアウトを含む。シリアル番号・コンピューター名は diag が伏せる)
- 画面の写真 (PreOS/WinPE 内はファイルに残らない表示がある)

回収物にシリアル番号やユーザー名が残っていないことを目視で確認してから
記録する (diag は伏せ字済みだが、手取りのログは素のまま)。

## 結果の記録

- 記録シートの組み合わせ表 + 手順ごとの ok/再現手順を残す。
- 通った台は README の検証表の **実機** 列を更新する
  (例: 「起動時実行 (データパーティション)」「起動時実行で C: 自体を移動」
  「WinPE ブートメディア」の行に、台数と構成を書く。VMware 列は触らない)。
- 見つかった問題は個別 Issue。原因不明のまま残す項目は「未確認」として
  README から誇張しない。
