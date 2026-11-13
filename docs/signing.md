# コード署名 (SignPath) のセットアップ (#8)

リリース物 (`partmove.exe` / `ssdclone.exe` / `disk-manage-gui.exe` と
インストーラ `*-setup.exe`) の Authenticode 署名を
[SignPath](https://signpath.io/) の **Open Source プラン** (無料) で行う。

## なぜ CI 経由か

OSS プランでは署名申請を **trusted build system からしか受け付けない**
(API トークンを持つ第三者や手元の PC からの申請は拒否される。
`Submit-SigningRequest` の `-Origin` も trusted build system 専用)。
そのため署名はローカルスクリプトではなく
`.github/workflows/release-sign.yml` が行う。GitHub connector が
「このアーティファクトはこのリポジトリの GitHub ホスト runner の
ワークフローで作られた」こと (origin 検証) を担保する。

## 一回だけやる設定

1. **SignPath Foundation への申請**: OSS プランは SignPath Foundation が
   審査する。[申請フォーム](https://signpath.org/apply) から申し込む
   (フォームの氏名・メールアドレスで SignPath アカウントが作られる。
   オープンソースプロジェクトの審査あり)。承認後に
   <https://app.signpath.io/> で組織を作る。
2. **プロジェクト**: SignPath 側でプロジェクトと署名ポリシー
   (`test-signing` / `release-signing`) を作成。スラッグを控える。
3. **GitHub を trusted build system として接続**:
   - 組織の設定に定義済みの *GitHub.com* trusted build system を追加し、
     上のプロジェクトにリンクする。
   - 監査ログ評価のため
     [SignPath GitHub App](https://github.com/apps/signpath) をこの
     リポジトリにインストールする。
4. **証明書**: OSS プランでは SignPath が発行する証明書を使う
   (プロジェクトに証明書を作り、署名ポリシーに紐付ける)。
5. **artifact configuration**: 提出物は GitHub Actions の artifact
   (= zip) なので、zip 内の exe をまとめて署名する設定を 1 つ作る:

   ```xml
   <artifact-configuration xmlns="http://signpath.io/artifact-configuration/v1">
     <zip-file>
       <file-set>
         <include path="*.exe" />
       </file-set>
       <pe-sign>
         <file-set>
           <include path="*.exe" />
         </file-set>
       </pe-sign>
     </zip-file>
   </artifact-configuration>
   ```

   (実際の XML 構文は SignPath の
   [artifact configuration リファレンス](https://docs.signpath.io/artifact-configuration/)
   を参照。) exe の zip でもインストーラ 1 本の zip でもこの 1 設定で済む。
6. **API トークン**: submitter 権限のユーザー (または CI ユーザー) の
   API トークンを発行する。
7. **リポジトリの設定** (Settings → Secrets and variables → Actions):
   - Secrets: `SIGNPATH_API_TOKEN`
   - Variables: `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT_SLUG`,
     `SIGNPATH_SIGNING_POLICY_SLUG`, `SIGNPATH_ARTIFACT_CONFIG`
     (5 で作った設定のスラッグ)

## 署名付きリリースの作り方

```powershell
# 署名だけ (成果物は workflow artifacts の release-files に出る)
gh workflow run release-sign.yml -f ref=main
gh run watch

# 署名 + タグ + GitHub プレリリース
gh workflow run release-sign.yml -f ref=main -f publish=true
```

ワークフローは windows-latest で `cargo test` → crt-static リリース
ビルド → import チェック → exe 3 本の署名 → 署名済み exe から
インストーラを組み立て → インストーラ自体も署名 → zip +
`SHA256SUMS.txt` を作る。署名前にビルドと import チェックが通るので、
署名できない成果物に申請を消費しない。

## ローカルの `scripts/release.ps1` との関係

`release.ps1` は署名なしのローカルビルド/プレリリース用として残る。
`check.ps1` (TLA+ モデル検査など CI に載せていない重い検査) は引き続き
リリース前にローカルで回すこと。署名付きで出す場合は CI 側だけを使い、
両者の `SHA256SUMS.txt` が一致することはない (署名でバイナリが変わる)。

## セキュリティ上の注意

- `SIGNPATH_API_TOKEN` は Secrets へ。リポジトリ・ログ・このドキュメントに
  トークンを書かない。
- OSS プランは「全ジョブが GitHub ホスト runner」が要件。self-hosted
  runner に変えると申請が拒否される。
- 署名ポリシー `release-signing` の申請は SignPath 側で承認待ちに
  できる。最初は `test-signing` で配線を確かめるとよい。
