# 設計メモ: 起動時実行 / PreOS 環境 (#14)

- ステータス: 合意済み (2026-10-26、論点はすべて推奨案で決定。末尾の「決定事項」)
- 関連: #19 エピック、#13 (オフライン NTFS 縮小の実行基盤としてこれに依存)
- 日付: 2026-10-26

## 目的

稼働中の Windows ではロック・ディスマウントできないボリューム (C: 自身) を対象にした操作を、
OS の外 (PreOS) で実行する基盤を作る。

現状の制約:

- `partmove` は移動するボリュームをコピー中ずっと lock + dismount で保持する必要があり、
  C: はロックできないので動かせない (README「C: 自体は動かせない」)
- `allocate` の `Shrink`/`Extend`/`Winre*` ステップは Windows に委譲している
  (`Resize-Partition`、`reagentc`)。これらは OS 稼働中にしか使えない
- BitLocker ボリューム、稼働中に開かれているファイル (pagefile 等) も同じく制約になる

OS 外なら全ボリュームが冷えた状態で見えるので、エンジン (engine.rs) は無改造で動くはず
(チャンクコピー + GPT 書き換え + ジャーナルはすべて生 I/O で完結する)。

## 方式の比較

### 実行環境 (イメージの元)

| 方式 | 概要 | 利点 | 欠点 |
|---|---|---|---|
| **A. ADK WinPE** | Windows ADK + WinPE アドオンで `copype` → `MakeWinPEMedia` (USB/ISO) | 公式・標準手順。ドライバ追加も自由 | ユーザーに ADK (~数 GB) の導入を要求。メディア作成・起動が手動のため「予約→自動実行→復帰」に向かない。ビルド済み WinPE の再配布はライセンス上できない (ADK 条項は自社デバイス保守用途) |
| **B. ローカル WinRE 派生** (推奨) | マシンに既にある `winre.wim` をコピーして改造 (`winpeshl.ini` 等でツール起動) | ダウンロード不要。ユーザーの Windows ライセンスに含まれるイメージをそのマシン上で使うだけなので再配布問題なし。WinRE は BitLocker (FVE) スタックと diskpart を内蔵。そのマシンで起動実績のある環境 | `winre.wim` が無い環境では使えない (WinRE 無効・破損時のフォールバックが要る)。Windows Update で元イメージが更新されるたびに作り直し |
| **C. 登録済み WinRE を直接改造** | `reagentc /boottore` で既定の WinRE に入り、そこで実行 | BCD エントリを増やさない | 登録中の WinRE イメージ自体を書き換えるので、失敗すると正規の回復環境まで失う。却下 |
| **D. ネイティブアプリ** (autochk 系) | `BootExecute` で Win32 サブシステム起動前に動く native アプリ | 再起動のみで済む | ntdll しか使えず、ディスク IOCTL・ファイル I/O の全面書き換えが必要。ツールは Win32 アプリなので現実的でない。却下 |
| **E. セカンド Windows** | 保守用 Windows を別途インストールしてデュアルブート | フル機能が動く | 構築が重すぎる。却下 |

### 起動の仕掛け (B を選んだ前提)

| 方式 | 概要 | 利点 | 欠点 |
|---|---|---|---|
| **BCD ワンショット** (推奨) | 専用エントリを作り `bcdedit /bootsequence {guid}` で次回 1 回だけ起動 | 失敗しても次の起動は自動で通常起動に戻る (消費済みだから)。既存エントリを一切壊さない | bcdedit の ramdisk エントリ手続きを正確に踏む必要がある (VMware で検証) |
| `reagentc /boottore` | 登録済み WinRE を次回起動に指定 | 1 コマンド | 起動先が「登録された WinRE」固定 = C 方式と同じ問題 (登録イメージの改造が要る)。却下 |
| 恒久的な BCD エントリ | ブートメニューに常時出す | 手動復旧には便利 | 誤選択・恒常的な変更。ワンショットで足りる。補助用途に留める |

## 推奨案

**方式 B (ローカル `winre.wim` 派生) + BCD ワンショット (`/bootsequence`)** で、
「予約 → 再起動 → PreOS でジャーナル付き実行 → 通常起動へ自動復帰」を作る。

### 全体像

```
ホスト上 (通常の Windows):
  partmove <op> ... --preos           (あるいは GUI の「再起動して実行」)
    1. 計画と事前チェックは従来どおり (dry run → --apply ゲートはここで完結)
    2. キューファイル (操作仕様 = 複合ジャーナルの初期状態) をジャーナル用
       パーティションへ書く (temp + fsync + durable rename、既存 write_journal と同じ)
    3. 実行用 WIM をステージング: winre.wim をコピー → DISM でマウント →
       partmove.exe (静的 CRT 済み) + 起動フック (winpeshl.ini or startnet.cmd) を注入
       → commit → 固定パスへ durable rename
    4. WinRE の BCD エントリを /copy し、ramdisk 参照を 3 の WIM へ向けた専用エントリを作成
    5. bcdedit /bootsequence {新エントリ} → ユーザー確認のうえ再起動
PreOS (WinRE 派生環境):
    6. partmove preos-run が自動起動 (winpeshl.ini の [LaunchApps])
    7. 全ディスクのパーティションを走査し、固定相対パス \disk-manage\preos\queue.txt
       を持つボリュームを特定 (複数見つかったら拒否 = あいまいな予約は実行しない)
    8. キューを現在のディスクと照合 (disk GUID・全パーティション GUID/位置/長さ —
       既存ジャーナル照合と同じ機構)。ずれていれば何もせず再起動
    9. 操作を実行。進捗は同じファイル (既存ジャーナル機構) に逐次保存 + コンソール表示
   10. 完了したら result ファイルを書いて wpeutil reboot
ホストへ復帰:
   11. bootsequence は消費済みなので自動で通常起動。
       GUI/CLI が result とジャーナル残骸を読んで報告・後片付け
```

### 各要素の設計

**キューファイルとジャーナルの形式・置き場所**

- 形式は既存ジャーナルの延長: `key=value` テキスト。キューファイル = 複合ジャーナル
  (alloc.rs の `AllocJournal` と同型、`kind=preos`) の `done=0` 初期状態に、実行に必要な
  パラメータ全部 + 本体の SHA-256 行を付けたもの。破損はハッシュ不一致で検出し、
  GUID 照合で「腐った/別物のキューで盲目的に動く」ことを既存機構のまま防ぐ
- 置き場所: **現行の不変条件「ジャーナルは変更対象と別のディスク」を緩和する**。
  単一ディスク機で C: を触るには同一ディスク上に置くほかない。提案する新ルール:
  - ジャーナル/キューは「その操作が書き込む全範囲 (移動元/先、GPT 更新以外に
    メタデータを触る範囲) と重ならないパーティション」上。候補は ESP → 回復パーティション
    → データパーティション → 別ディスクの順で、キュー時に検証してパーティション GUID を
    記録し、PreOS 開始時に再検証する
  - ESP/MSR を書き換え対象に含む操作は拒否 (ジャーナルの避難先を ESP に固定できる保証が
    欲しいので、ESP を触る操作は v1 の対象外)
  - どの候補も無い (全パーティションが書き換え対象) 場合は別ディスクか USB を要求し、
    無ければ予約自体を拒否
- PreOS 内でドライブレターは当てにならず `\\.\PhysicalDriveN` の番号もホストとずれうる。
  キューとジャーナルの照合はすべて GUID ベース (既存どおり)

**WIM のステージング**

- 元イメージの場所: `reagentc /info` の位置 (回復パーティション `\Recovery\WindowsRE\
  Winre.wim`)、無効時は `C:\Windows\System32\Recovery\Winre.wim`。win.rs の
  `winre_location`/`stage_winre` の仕組みがそのまま使える
- DISM は in-box (`dism /Mount-Image`)、ADK 不要
- 注入するもの: `partmove.exe` (既に `+crt-static` ビルドなので VC++ ランタイム不要)、
  起動フック。`winpeshl.ini` の `[LaunchApps]` を第一候補、効かない場合 `startnet.cmd`
  (要 VMware での実検証。最終手段として recenv 差し替えは避けたい)
- 完成まで BCD に登録しないので、半端な WIM がブートされることはない
- 置き場所: 回復パーティション `\Recovery\disk-manage\preos.wim` (容量があれば)、
  なければ `C:\disk-manage\preos.wim`。C: 上にあっても ramdisk に全部ロードされるので
  起動後に C: を触ってよいが、中断後の再予約では WIM を毎回作り直すので問題ない
  (元の winre.wim は触らない)

**BCD**

- `bcdedit /copy {winre-entry}` で既存の WinRE 起動エントリ (ramdisk OS ローダ) を複製し、
  `device`/`osdevice` の ramdisk パスだけ自前 WIM に向ける。`{ramdiskoptions}`/SDI は
  既存のものを再利用する想定 (要検証)
- `bcdedit /bootsequence {新エントリ}` = 次の 1 回だけ。失敗・完走・電源断いずれでも、
  その次は通常起動。解除は `bcdedit /deletevalue {bootmgr} bootsequence`
- `{default}` と登録済み WinRE エントリには一切触れない → PC の回復機能は無傷

**BitLocker との兼ね合い**

- v1 では既存どおり `-FVE-FS-` ボリュームのある操作は拒否でよい
- ただし「C: に BitLocker がある環境で、暗号化済みパーティションを動かさない操作」でも、
  パーティションを動かすと TPM の計測が変わり次回起動で回復キーを要求されうる。
  予約時に `manage-bde -status` を見て、プロテクターが TPM 系なら
  「先に `manage-bde -protectors -disable C: -RebootCount 2` で一時停止する」ことを案内/
  実行する (ユーザー同意前提)。suspend は中身の復号ではないのでクラスタは暗号文のまま
  = 生コピーは壊れない
- 将来 (#13 の C: への適用) は平文ビューが要る。WinRE には FVE スタックがあるので、
  suspend 済み (クリアキー) ボリュームは PreOS でも平文 NTFS として開ける見込み。要検証

**Secure Boot / 署名**

- ramdisk WIM ブートでも、WIM 内の `winload.efi`/カーネルは Secure Boot が署名を検査する。
  `winre.wim` 由来 = Microsoft 署名済みなので通る
- 注入する partmove.exe は起動チェーンの外 (WinPE 内の通常プロセス) なので
  無署名でよい。コード署名 (#8) が無くてもこの設計では問題にならない
- ドライバの追加はしない方針なので、署名面の追加課題はないはず (VMware で SB オンも
  試したいが、Workstation 15.5 の SB 対応は限定的 → 実機課題として残す)

**進捗の見せ方**

- PreOS 中はコンソールに従来どおりの英語進捗行を出す (エンジンの progress コールバック)
- 永続側の記録はジャーナルファイルそのもの (チャンクごとに保存済み) + 終了時に
  `result.txt` (成否、終了時刻、実施した step 一覧、エラーメッセージ) をジャーナルと
  同じ場所へ。復帰後にホスト側 GUI/CLI が読んで「予約 → 実行 → 結果」を表示する
- 完了時は `wpeutil reboot` で自動復帰。ユーザーが電源を切ってもジャーナルから再開できる

**実行できる操作 (v1)**

- エンジンの move を任意パーティションに (C: 自身を含む)。PreOS では全ボリュームが
  アンマウントなので lock の必要がなく、`--allow-system-disk` 概念も無関係
- `Resize-Partition` / `reagentc` / WMI / VSS は PreOS に無いので、alloc.rs の
  Shrink/Extend/Winre* ステップは PreOS では動かせない。v1 のキューは move 系のみとし、
  複合操作が必要なら「ホスト側フェーズ (WinRE 無効化・事前チェック・可能な縮小) →
  PreOS (move 群) → ホスト側フェーズ (拡張・WinRE 再有効化・報告)」に分ける
- #13 が入ればキューのプリミティブに `ntfs_shrink` が加わり、これが本命の用途になる

### 維持する不変条件 (CLAUDE.md から)

- チャンク ≤ 移動距離、ジャーナルの fsync + durable rename、MOVING タイプで隠してから
  コピー、開始位置+タイプを 1 回の `IOCTL_DISK_SET_DRIVE_LAYOUT_EX` で戻す、
  再開時の GUID/位置/長さ/タイプ照合 — PreOS でも同一コードが守る
- `--apply` ゲートは**予約時**にホストで完結させる (PreOS で確認プロンプトは出さない。
  キュー = 確認済み計画)。実行ログにも予約を記録する
- ボリューム列挙は失敗時に閉じる (見えないボリュームがあればキュー不成立)
- 新規: 「ジャーナル/キューの置き場所は操作の書き換え範囲と不連続」をキュー時と
  PreOS 開始時の二重で検証

## 失敗モードと対策

| 段階 | 失敗 | 対策 |
|---|---|---|
| キュー書き込み中 | 電源断で半端なファイル | temp+fsync+durable rename (既存 write_journal)。SHA-256 行で破損検出 |
| WIM ステージング中 | DISM mount/commit 失敗・残骸 | 完成まで BCD に登録しない。残骸マウントポイントは次回 `dism /cleanup-mountpoints`。予約全体をロールバック |
| 予約後・再起動前 | ユーザーが再起動しない | 無害。`partmove preos --cancel` で bootsequence 解除 + キュー/WIM 削除 |
| PreOS 起動 | WIM 破損・読み込み失敗 | bootsequence は 1 発きりなので次は通常起動。ホスト側が「キュー未消費」を検出して再予約を案内 |
| PreOS 開始時 | キューとディスク状態の不一致 (予約後に別の変更) | 何も書かず再起動。ホストで「計画が古くなった」と報告 |
| 操作途中 | 電源断/ハング | MOVING タイプのまま → Windows はマウントしない (既存不変条件)。次回予約で同じジャーナルから resume。ハング時はユーザーがリセットするだけ |
| 結果書き込み前 | 操作は完了したが result 未作成 | ジャーナル remove 済み + result 無し = 「完了したが結果不明」と表示し、ディスク状態を read-only で再確認させる |
| PreOS 環境自体が起動しない (構築バグ) | ブートに失敗 | 通常起動に戻るだけ。登録済み WinRE を触っていないので回復環境は無傷 |
| Windows 側で BitLocker 回復キー要求 | 移動で TPM 計測が変化 | 予約時の検査で suspend を案内/実行 (上記) |
| 悪意ある/壊れたキュー | 改ざん | ProgramData (管理者 ACL) 置き場 + SHA-256 + 全 GUID 照合。署名までは v1 では行わない (要検討事項) |

## 検証計画

`tests/vmware/boot-test.ps1` の系譜で `preos-test.ps1` (仮) を追加。ゲスト内の操作は
guest.ps1 同様にスクリプト化し、出力はシリアル → `guest |` ログに流す。

1. **正常系**: VM 構築時に `ESP | MSR | C | gap 1 GiB | 回復 | Data` の配置を作る。
   ゲスト内で `partmove move <disk> <C> --by +1G --preos` を予約 → 再起動 →
   PreOS で C: が 1 GiB 移動 → 自動復帰 → Windows が起動し、ハッシュ照合・
   `Repair-Volume -Scan`・`partmove list` で位置確認。C: が「移動側」でも
   BCD (パーティション GUID 参照) で無事起動することを確認 — 本質的な検証点
2. **途中電源断**: PreOS のコピー中に `vmrun stop` (電源断相当) で各段階を断つ:
   - キュー済み・PreOS 起動前 / コピー途中 / GPT 復帰直前 / result 書き込み直前
   → 再度予約 (または同じキューのまま再 PreOS) → resume で完走 → 検証
3. **失敗系**: キューの disk GUID を壊す / 別状態で予約 → PreOS が何も書かずに
   戻ること、Windows が普通に起動すること。bootsequence 未設定で staged WIM だけ
   残る場合も無害であること
4. **WinRE の無傷確認**: 予約→実行→復帰のあと `reagentc /info` が依然 Enabled、
   F8 回復 / `reagentc /boottore` が正常に WinRE に入ること
5. **シャットダウン中キャンセル**: `--cancel` で bootsequence 解除され通常起動すること
6. VHDX 側: キュー/ジャーナルのパース・検証・armed 判定は Win32 非依存にして
   `tests/*_pbt.rs` 系の単体/PBT で潰す (クラッシュ注入も既存 Fault 機構の再利用)

## 未解決の論点 (maintainer への質問)

1. **起動フックの確実性**: `winpeshl.ini` が winre.wim ベースの環境で必ず効くか、
   `startnet.cmd` まで含めて実機/VM で確認が要る。MS の文面は「カスタム回復ツールは
   独自 WIM + BCD エントリ」を想定しており、WinRE 派生での LaunchApps 実測が未確認
2. **`winre.wim` が無い環境** (WinRE 破損・未設定、OEM の独自回復構成):
   ADK WinPE へのフォールバック案内でよいか。検出時の拒否文言の方針
3. **ESP にジャーナルを置くことへの許容度**: ESP は FAT32 で Windows からは
   `mountvol` が要る。小さなテキストファイル 1-2 個だが、ESP を汚す設計への同意を得たい。
   回復パーティションを優先候補にすべきか (ただし回復は移動対象になりうる)
4. **suspend 自動実行の是非**: BitLocker 環境での予約時に `-protectors -disable` を
   ツールが実行するか、ユーザー手順の案内に留めるか (仮想メモリ変更と同じく
   明示アクションにしたいが GUI ボタン化するか)
5. **キューの署名**: ProgramData 配下 + 管理者 ACL + ハッシュで足りるか。ローカル
   管理者はどうせ全権を持つので署名は過剰かもしれないが、複数ツールが同じ場所を
   使う将来を見据えるか
6. **PreOS 内の言語/表示**: コンソールは英語進捗のままか (現行 CLI と同じ方針でよいはず)
7. **WIM の再利用**: キューのたびに DISM commit する (数分) vs 一度作った staged WIM を
   使い回す (元 winre.wim の更新に追随しなくなる)。初版は「毎回作り直し」で安全側に
   倒すつもりだが、体感速度が問題になるか
8. **GUI との接続**: チェックリストの `Action` に `PreosReboot` 系を足す想定。
   json-protocol.md に `queue`/`queued`/`result` イベントの追加が必要 — この設計で
   進めるなら別途プロトコル案を出す

## 決定事項 (2026-10-26)

maintainer の回答: 論点はすべて推奨案で進める。

1. 起動フック: `winpeshl.ini` の `[LaunchApps]` を第一候補にし、効かなければ `startnet.cmd`。どちらも VMware で実測して決める
2. `winre.wim` が無い環境: v1 では予約を拒否し、ADK WinPE のメディアを手で作る手順を案内する (自動フォールバックはしない)
3. ジャーナル / キューの置き場所: 本文の順 (ESP → 回復パーティション → データパーティション → 別ディスク) で、操作の書き換え範囲と重ならないものを選ぶ。ESP に小さなファイルを置くことは許容する
4. BitLocker の一時停止: 自動では実行しない。事前チェックで案内し、GUI ではページファイルと同じく明示的なボタン (Action) にする
5. キューの署名: しない。ProgramData の管理者 ACL + SHA-256 + GUID 照合で十分とする
6. PreOS 内の表示: 現行 CLI と同じ英語の進捗行
7. WIM: 予約のたびに作り直す (安全側)。速度が問題になってから再利用を検討する
8. GUI: チェックリストの `Action` に PreOS 用の再起動を足し、json-protocol.md に `queue` / `queued` / `result` イベントを追加する (実装時にプロトコル案を出す)
