# コード署名 (SignPath、#8)

リリース物 (`partmove.exe`・`ssdclone.exe`・`disk-manage-gui.exe` と
Inno Setup の `-setup.exe`) は SignPath の OSS 向け無料枠で署名する。
`scripts\sign.ps1` がファイル群を 1 つの署名リクエストとして送り、
署名済みのもので置き換える。`scripts\release.ps1 -Sign` でリリース手順に
組み込まれる (exe → zip/インストーラ → インストーラ自体、の順に 2 回)。

## 一度だけのセットアップ (管理者が行う)

1. **SignPath に申請する**: <https://signpath.io> でアカウントを作り、
   Open Source プログラムへ申請する (審査あり。OSS であること・公開
   リポジトリ・ライセンスが条件)。
2. **プロジェクトを作る**: ダッシュボードで新規プロジェクト、slug は
   `disk-manage` (変えるなら `SIGNPATH_PROJECT_SLUG` で指定)。
3. **署名ポリシー**: `release-signing` という slug の release-signing
   ポリシーを作る (変えるなら `SIGNPATH_POLICY_SLUG`)。
4. **artifact configuration を 2 つ作る**:
   - **zip 用**: 提出物が複数ファイルのとき `*.exe` の各メンバに署名する
     設定 (deep signing。メンバ名で絞るなら `partmove.exe` /
     `ssdclone.exe` / `disk-manage-gui.exe`)。
   - **単一 exe 用**: 提出物そのもの (`-setup.exe`) に署名する設定。
   デフォルトをプロジェクトに 1 つ設定しておけば `SIGNPATH_ARTIFACT_CONFIG_SLUG`
   は不要。使い分けるならスクリプト側でファイル数に応じて切り替える
   (今の sign.ps1 は複数ファイルを zip 化して 1 リクエストにする)。
5. **API ユーザーを作る**: CI 用のユーザーを作り API トークンを発行、
   上のプロジェクト・ポリシーでの submit 権限を与える。
6. **ローカルに設定する**:
   ```powershell
   [Environment]::SetEnvironmentVariable('SIGNPATH_ORGANIZATION_ID', '<組織の GUID>', 'User')
   [Environment]::SetEnvironmentVariable('SIGNPATH_API_TOKEN', '<API トークン>', 'User')
   Install-Module SignPath -Scope CurrentUser
   ```
   `SIGNPATH_PROJECT_SLUG` / `SIGNPATH_POLICY_SLUG` / `SIGNPATH_ARTIFACT_CONFIG_SLUG`
   は既定と違うときだけ。
7. トークンはリポジトリに入れない。ユーザー環境変数かパスワード管理から。

## 使い方

```powershell
pwsh -File scripts\release.ps1 -Sign                    # 署名つきでビルド
pwsh -File scripts\release.ps1 -Sign -Publish -Notes notes.md
pwsh -File scripts\sign.ps1 -File foo.exe               # 単発の署名
```

- `-Sign` は環境変数とモジュールを先に確かめてから、check.ps1 / ビルドを
  回す。途中失敗で署名リクエストを無駄にしない順。
- 署名は先に exe 3 本 (1 リクエスト、zip で一括)、次に出来上がった
  `-setup.exe` (1 リクエスト)。インストーラは署名済みの exe を内包する。
- 手動承認のあるポリシーにした場合、`-WaitForCompletion` が承認待ちで
  ブロックする (タイムアウトはモジュールの既定)。

## 確認

- `Get-AuthenticodeSignature` で各 exe の Status が `Valid`、署名者が
  SignPath 発行の証明書であること。
- zip と `-setup.exe` の中身 (exe) も署名済みであること
  (インストーラの内部は deep-sign ではなく、署名済み exe を梱包する方式)。
- SHA256SUMS.txt は署名後のファイルで計算される (署名でバイナリが変わる
  ため、未署名ハッシュとは一致しないことに注意)。

## 断ったとき

SignPath が落ちる・タイムアウトする場合、`-Sign` なしの今までどおりの
無署名リリースに戻れる。署名はリリースの必須条件ではなく、SmartScreen の
警告を消すための付加価値として位置付ける。
