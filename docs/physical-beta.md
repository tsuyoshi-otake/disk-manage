# 実機ベータ: 起動時実行 (PreOS) と WinPE メディアの実機検証 (#57)

#1 (partmove / ssdclone の物理ディスク検証) の続き。起動時実行 (`move --preos` /
`allocate --preos` / `split|merge --preos`) と `partmove media` の WinPE ブート
メディアを、VMware では出ない差 (メーカー独自ファームウェア、Secure Boot、
OEM 回復パーティション、NVMe / Intel RST・VMD) のある実機で確かめる。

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
| ディスク接続 | SATA AHCI / NVMe / Intel RST・VMD | WinPE (WinRE 由来) にその接続のドライバがあるか。VMD は取りこぼしの多い代表的ケース: 見えなければ Windows 用ドライバをメディアに積む手順が要る |
| WinRE の置き場所 | Windows Setup 由来の回復パーティション / OEM 回復 / 無効 (reagentc /info で Disabled) | PreOS イメージの置き場所の選択が変わる。OEM イメージは古い・カスタム版がある。Disabled なら ADK 手順の案内が出るはず |
| Windows | 10 / 11、エディション、バージョン | BCD ・reagentc の世代差 |
| 起動ドライブ | 内蔵 SSD 直付 / USB / eMMC | 外付け経路は PreOS の列挙で別扱いになる可能性 |
| BitLocker | なし / TPM / パスワード | 暗号化 C: の起動時実行は保護の一時停止が前提 (下の手順)。TPM 実機でしか出ないシール差がある |
| 記憶域構成 | ベーシック GPT のみ | 対象外: MBR、LDM、Storage Spaces、RAID (RST の fake RAID 含む) はそもそも拒否されるはず — 拒否の出方も記録する |

組み合わせの例 (10 台):
SATA+SB なしの自作 (Win10)、NVMe+SB の DELL (Win11, TPM-BDE)、NVMe+SB の Lenovo
(Win11)、VMD モードの HP (Win11)、OEM 回復の NEC (Win11)、USB SSD 起動、
WinRE Disabled の 1 台、パスワード保護 BDE の 1 台、残り手持ちの多様な 2 台。

## 事前準備 (全台共通)

1. **フルバックアップ**。ディスクイメージで取る (Windows バックアップ、
   Macrium、あるいは別ディスクへ `partmove backup`)。バックアップからの復元
   手順も先に確かめておく。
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

## 各台の試験手順

各手順の実行前後で `partmove preos --status` とレイアウト
(`partmove list 0` / `Get-Partition`) を記録する。

### A. データパーティションの起動時実行

1. データパーティション (D: など) に検証用ファイルを置き、ハッシュを控える。
2. 手前の空きを作って `partmove move 0 <N> --by +256M --preos --apply` で
   移動を予約 → **再起動** (シャットダウンではなく。
   高速スタートアップが有効だとシャットダウンは休止し、PreOS は何も書かない)。
3. 戻ってきたら `preos --status` で結果を確認、位置とハッシュを照合、
   `Repair-Volume -DriveLetter D: -Scan` が NoErrorsFound。
4. 予約だけして `preos --cancel` → bootsequence が消えることも確かめる。

### B. C: の起動時実行 (WinPE メディアを挿した状態で)

1. C: に検証用ファイル + ハッシュ。
2. BitLocker がある台は `manage-bde -protectors -disable C: -RebootCount 2`
   で保護を一時停止 (有効なままだと予約時に拒否されて案内が出る — その確認も記録)。
3. `partmove move 0 <Cの番号> --by +256M --preos --apply` で +256 MiB の移動。
4. 再起動 → 移動した C: から Windows が起動 → 位置・ハッシュ・
   `Repair-Volume`・`reagentc /info` (WinRE 有効のまま)・
   `bcdedit /enum {current}` (partition=C:) を確認。
5. 後ろの空きへ `partmove resize 0 <N> --by "+256M" --apply` で拡張して
   再スキャン (伸びた領域の NTFS が正しいか)。

### C. 実行中の電源断 → 自動再開

1. A か B を再度予約し、PreOS がコピーを始めたタイミングで電源ボタン長押し
   (移動量が見えるよう、数 GB のファイルを含む移動にする)。
2. 再投入 → PreOS が自分を再武装しているので (`run.log` に `armed`)、
   そのまま続きから実行して完了するはず。
3. 位置・ハッシュ照合。C: の移動中なら、固定された起動の既定で PreOS に
   戻ること・完了後に既定が元に戻ることも確認 (`bcdedit`)。
4. 3 回続けて切る試験は任意: 3 回目は再武装せず Windows が `interrupted`
   で起動 → `--cancel` は移動中なので拒否 → `--rearm` で完走。

### D. メディアからの起動と `preos-run`

1. ファームウェアのブートメニューで作った USB メモリを選んで起動
   (Secure Boot は有効のまま — `bootmgfw.efi` が Microsoft 署名のはず)。
2. WinPE のコマンドプロンプトで `partmove disks`、`partmove list 0` が
   動くこと (接続方式のドライバ確認を兼ねる: ディスクが見えなければ記録)。
3. キューが残っていれば `partmove preos-run` で実行 → 完了を確認。
4. 予約したまま電源を落とした状態からでも同じ確認ができるとよい。

### E. (#1 引き継ぎ、任意の台で)

- **partmove**: 移動中に USB ケース経由のソースを抜く / 電源断 →
  挿し直して `partmove resume --journal <journal> --apply` → 完走・データ一致。
- **ssdclone**: 実機のシステムディスク → USB ケースの SSD へ複製 →
  入れ替えて起動 (フルバックアップ済み・持ち主の同意の上で)。
- **ssdclone**: SATA → NVMe など接続方式が変わる入れ替えで起動するか。
- **データディスクの複製後**: 宛先が `OfflineReason=Collision` のまま残る件、
  `Set-Disk -IsOffline $false` の案内が出るか確認 (README/実装を確認)。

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
- 通った台は README の検証表に「実機」列として追記する
  (例: 「起動時実行 (データパーティション)」「起動時実行で C: 自体を移動」
  「WinPE ブートメディア」の VMware 列に、台数と構成を書く)。
- 見つかった問題は個別 Issue。原因不明のまま残す項目は「未確認」として
  README から誇張しない。
