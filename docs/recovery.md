# 途中で止まったとき・失敗したときの復旧手順

English: [recovery.en.md](recovery.en.md)

電源断・エラー・強制終了で操作が止まったときに、何をすればよいかを症状別にまとめたものです。
各コマンドの詳しい説明は [README](../README.md) の該当する節にあります。

## まず、やってはいけないこと

止まった直後のディスクは「途中の状態」ですが、続きを実行できるように作られています。
次のことをすると、その続きができなくなります。

- **ジャーナル (`partmove.journal`) を消さない・編集しない。** コピーがどこまで進んだかは
  ジャーナルにしか記録されていません。`ntfs-shrink` は隣に `<ジャーナル>.plan`
  (例: `partmove.journal.plan`) も置き、これがなければ再開できません。`recluster` と
  `fsconvert --to fat32` の `--stage` フォルダも触らないでください。実行の途中では、
  そこにしかないファイルがあります。
- **見えなくなったパーティションをフォーマット・削除・初期化しない。** 移動中のパーティションは、
  Windows がマウントしないよう専用の種類 (`MOVING`) に変えてあり、ブートセクタも隠してあります。
  エクスプローラーからドライブが消え、「ディスクの管理」では種類不明のパーティションに見えますが、
  データはそのままです。
- **そのパーティションに chkdsk や他社のパーティションソフト・復旧ソフトを実行しない。**
- **別の partmove の操作を同じディスクに始めない。** 先に止まった操作を完了させます。

## 1. Windows の実行中に止まった (ジャーナルのある操作)

対象: `move`、`allocate` (C: を広げる)、`split`、`merge`、`recluster`、
`fsconvert --to fat32`、`ntfs-shrink`

**GUI:** disk-manage を開き、左の「中断した作業を再開」から実行します。再開できるのは
GUI から始めた作業 (`%ProgramData%\disk-manage\partmove.journal`) だけです。CLI から始めた作業は、
下の CLI で再開します。

**CLI:** 管理者として開いたターミナルで、まず `--apply` なしで内容を確かめてから実行します。

```
partmove resume --journal <ジャーナル>                                  # 何を再開するかを表示するだけ
partmove resume --journal <ジャーナル> --apply [--allow-system-disk]    # 続きを実行
```

- ジャーナルの場所:
  - CLI で `--journal` を付けた場合はそのファイル。
  - CLI で付けなかった場合は、**コマンドを実行したときのカレントフォルダ**の `partmove.journal`
    (同じフォルダで `partmove resume` を実行すれば `--journal` は不要)。
  - GUI から実行した場合は `%ProgramData%\disk-manage\partmove.journal`。
- Windows の入ったディスクでは `--allow-system-disk` が必要です。
- 再開時はジャーナルを現在のディスク (ディスク GUID・パーティション GUID・位置・長さ・種類) と
  照合します。合わなければ何も書かずに拒否します。拒否されたら、ジャーナルもディスクも
  そのままにして [報告](#報告するとき) してください。
- `split`・`merge`・`recluster`・`fsconvert` はファイルを 1 つずつ「コピー → 照合 → 元を削除」の
  順で移すので、止まっている間はフォルダが両方のボリュームに分かれて見えます。どのファイルも
  少なくとも一方に完全な形で残っています。名前が `.dm-partial` で終わるファイルはコピー途中の
  ものなので、手で消したり名前を変えたりせず、`resume` に任せます。
- `ntfs-shrink` は、まだ何も動かしていない段階で止まっていた場合、`resume` が準備 (種類の変更と
  ブートセクタの隠蔽) を元に戻して終わることがあります。その場合はもう一度 `ntfs-shrink` を
  実行します。
- `allocate` が回復パーティションの手順 (`reagentc`) で止まったときも `resume` で続きから
  実行します。終わったら `reagentc /info` で Windows RE が Enabled になっていることを確かめます。

## 2. ジャーナルのない操作が止まった

これらはディスク自身が記録になっているか、公開前の状態で止まるので、**同じコマンドをもう一度
実行します**。

| 操作 | 止まったときの状態 | やること |
|---|---|---|
| `convert` (データディスクの MBR ⇔ GPT) | ディスクは必ずどちらかの形式として読める | 同じ `convert` をもう一度実行 |
| `copy`、`restore --new` | GPT エントリはデータの照合後に書くので、途中のパーティションは見えない | 同じコマンドをもう一度実行。エントリが書かれたあとに止まった場合はコピーは完成していて、`--size` の拡張だけが残ることがある (`Resize-Partition` で広げる) |
| `restore --part` | 上書き先のパーティションは書きかけ。イメージは無傷 | 同じ `restore` をもう一度実行 |
| `backup` | 正式名のファイルは検証が通ってからできる。元のパーティションには書かない | `<file>.tmp` が残っていれば未完成のイメージなので、消してからやり直す |
| `wipe` | パーティション消去は自分の範囲だけ、ディスク全体はテーブルから先に消える | もう一度実行 |
| `resize`、`delete`、`format`、`letter`、`label`、`set-type`、`set-attr` | 1 回の書き込みで終わる | `partmove list <disk#>` で結果を確かめ、必要ならもう一度実行 |
| `create` | GPT エントリ → フォーマット → ドライブ文字の順 | まず `partmove list <disk#>` で確かめ、新しいパーティションがあれば `create` は再実行しない。ファイルシステムがなければ `partmove format <disk#> <part#> --fs ... --apply`、ドライブ文字だけなければ `partmove letter <disk#> <part#> --set <X> --apply` |
| `ssdclone` | 元のディスクは読み取り専用で開くので無傷。宛先は GPT を最後に書くので、途中では有効なディスクに見えない | もう一度実行。宛先にパーティションテーブルがあると拒否されたら、宛先を `diskpart` の `clean` で空にしてから |
| `convert --allow-system-disk` (mbr2gpt) | 終了時に「まだ MBR」か「GPT になった」かを表示する | まだ MBR なら BIOS 起動のまま変わっていない。GPT になっていたら、表示された手順どおりファームウェアを UEFI 起動に切り替える。何も表示されないまま止まった (電源断など) ときは、`Get-Disk` (読み取り専用) でそのディスクの PartitionStyle (MBR か GPT) を確かめ、同じ判断をする |

## 3. 起動時実行 (PreOS) が止まった・失敗した

Windows が起動するなら、まず状態を見ます。GUI では起動時にホーム画面のバナーで知らせます。

```
partmove preos --status
```

| 状態 | やること |
|---|---|
| 予約済みで、まだ実行されていない | 「再起動」する (「シャットダウン」ではなく)。やめるなら `partmove preos --cancel` |
| 予約が使われたが実行されていない | PreOS が休止状態の Windows などを見つけ、何も書かずに戻ったとき。原因 (高速スタートアップでのシャットダウン、休止中の別の Windows、予約後に付けた BitLocker ディスクなど) を取り除き、`partmove preos --rearm` してから「再起動」 |
| 中断 (interrupted) | `--status` が "PreOS re-armed itself" または "the boot default points at the PreOS image" と表示するときは、そのまま「再起動」 (`--rearm` は不要)。そうでなければ `partmove preos --rearm` してから「再起動」 |
| 途中で失敗 (failed) | `--status` の実行ログで原因を確かめて取り除き、`partmove preos --rearm` してから「再起動」(GUI ではバナーの「再開する」)。移動が途中の間、`--cancel` は拒否されます。移動が途中でないのに `--rearm` が "the run failed and the queue no longer matches the disk" と拒否するときは、`partmove preos --cancel` してから元のコマンドをやり直します |
| missing | 予約のキューファイルが無いか読めない。`partmove preos --cancel` で片付く |
| 成功 | 何もしなくてよい |

- 電源断だけなら、PreOS は自分で次の起動を予約し直しているので、電源を入れれば続きを実行します。
  これは 3 回目の起動までで、それも途中で落ちたら Windows から `--rearm` します。
- `allocate --preos` の予約が縮小のあとで失敗した場合、ドナーは縮小済みで空き領域が残っています
  (予約もキューも残りません)。表示された案内に従ってください。

## 4. C: の移動中に止まり、Windows が起動しない

C: が半分動いた状態では Windows は起動できません。

1. **もう一度電源を入れる。** C: の移動中は、既定の起動先を PreOS に切り替えてあります。
   電源断なら PreOS に戻り、続きから実行して Windows に戻ります。
2. **それでも戻らないとき** (ステップが失敗した、起動先を切り替えられなかった、PreOS の
   イメージを動かす C: に置いていて `0xc000000f` が出る) は、`partmove media` で作った
   WinPE ブートメディアから起動します。開いたコマンドプロンプトで:

   ```
   partmove preos-run
   ```

   `preos-run` はキューを自分で見つけて続きを実行し、終わると (成功・失敗どちらでも)
   PC を再起動します。メディアの中では `partmove preos --status` は使えません (`no PreOS queue` と
   表示されます)。再起動のあと、Windows から `partmove preos --status` で結果を確かめてください。

- メディアは C: を動かす**前に**作っておいてください。作っていなかった場合は、別の Windows PC
  (UEFI・x64) に同じバージョンの disk-manage を入れて作ることになりますが、この経路は未検証です。
- メディアは Secure Boot 有効のまま、ファームウェアのブートメニューから起動します。
- メディアの中では BitLocker のロック解除はできません (暗号化したままの移動の続きは実行できます)。

## 5. ssdclone のあと

- **複製先が「オフライン」になる:** 元と同じディスク GUID なので、両方つないでいる間は正常です。
  元を外して入れ替えれば起動します。2 台目として使うなら、管理者 PowerShell で
  `Set-Disk -Number <N> -IsOffline $false`。
- **複製先から起動しない:** 元のディスクは無傷なので、元に戻せば今までどおり起動します。
  そのうえで [報告](#報告するとき) してください。
- **`--decrypt` で複製した:** 複製先は暗号化されていません。起動後すぐ BitLocker を掛け直します。

## 報告するとき

[Issues](https://github.com/tsuyoshi-otake/disk-manage/issues) へ (日本語でも英語でも)。
次のものがあると原因を追いやすくなります。

- `partmove diag` で作った zip (GUI ではログ画面の「診断ファイルを作る」)。調べるだけで何も
  書き換えません。シリアル番号・ユーザー名・コンピューター名は伏せ字になります。
- 実行ログ: `%ProgramData%\disk-manage\logs\partmove.log` / `ssdclone.log`
- 実行したコマンド (または GUI の画面)、止まったときの表示、ディスクの種類とパーティションの並び。

報告して返事を待つ間も、ジャーナルと止まったディスクはそのままにしておいてください。
