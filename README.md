<p align="center">
  <img src="assets/muselink-logo.png" alt="MuseLink アプリのアイコン" width="128">
</p>

<h1 align="center">MuseLink · Muse コネクタ</h1>

<p align="center">
  Muse が、あなたが許可したフォルダやドライブの中の Windows ローカルファイルを検索・読み取り・書き込みできるようにし、必要に応じて書き込み制限付きサンドボックスとローカル承認のもとでプロジェクトのコマンドも実行できるようにします。
</p>

<p align="center">
  <a href="README.md">日本語</a> · <a href="README.en.md">English</a> ·
  <a href="https://github.com/liru55/MuseLink/releases/latest">最新版をダウンロード</a> ·
  <a href="#使い方ガイド">使い方ガイド</a> · <a href="#ソースからビルド">ソースからビルド</a> ·
  <a href="CHANGELOG.md">更新履歴</a>
</p>

<p align="center">
  <img alt="Windows デスクトップアプリ" src="https://img.shields.io/badge/Windows-Desktop-0078D4?logo=windows&amp;logoColor=white">
  <img alt="Tauri 2" src="https://img.shields.io/badge/Tauri-2-24C8DB?logo=tauri&amp;logoColor=white">
  <a href="./LICENSE"><img alt="MIT License" src="https://img.shields.io/badge/License-MIT-green"></a>
</p>

## この fork について

このリポジトリは [Aenvo/MuseLink](https://github.com/Aenvo/MuseLink) の fork で、セキュリティ寄りのカスタマイズを加えています。

- **Tailscale の既定は Serve（tailnet 内のみ）**：公開インターネットへ露出する Funnel は、明示的に選んだ場合だけ有効になります。接続画面に公開範囲のセレクタがあり、Funnel を選ぶと強い警告を表示します。
- **トークンファイルに所有者限定の DACL を適用（Windows）**：トークン保存時に継承を断ち、所有ユーザーだけにフルコントロールを与えます。適用に失敗した場合はトークンファイルを残さず、保存自体を失敗として扱います（fail closed）。
- **初期状態では共有フォルダなし**：フォルダは利用者が明示的に選ぶまで何も共有しません（旧来の `Documents\MuseBridge` の自動登録は行いません）。

![接続状態、入口、ファイルアクセスの傾向を表示する MuseLink の概要ページ](assets/readme/zh-cn/overview.png)

## 画面プレビュー

右下の設定ガイドが、ファイルの許可、接続の準備、Muse への接続、初回試用の手順を案内します。あとから「ファイル権限」でフォルダやドライブの調整とローカルコマンド実行のオン／オフができ、「接続」で接続手順と専用トークンをコピーでき、「設定 → データ」でローカルのファイル索引、ログ、専用トークンを管理できます。

<table>
  <tr>
    <td width="33%" align="center">
      <a href="assets/readme/zh-cn/setup-guide.png"><img src="assets/readme/zh-cn/setup-guide.png" alt="接続タブと初回設定ガイド。Muse への接続ステップとコピー操作を表示"></a><br>
      <sub>初回設定 · Muse への接続</sub>
    </td>
    <td width="33%" align="center">
      <a href="assets/readme/zh-cn/file-access.png"><img src="assets/readme/zh-cn/file-access.png" alt="ファイル権限タブ。許可フォルダと書き込み制限付きコマンドサンドボックスの切り替えを表示"></a><br>
      <sub>ファイル権限 · 許可範囲とコマンドサンドボックス</sub>
    </td>
    <td width="33%" align="center">
      <a href="assets/readme/zh-cn/settings.png"><img src="assets/readme/zh-cn/settings.png" alt="設定タブ。一般の起動／トレイオプションとデータ管理を表示"></a><br>
      <sub>設定 · 一般とデータ</sub>
    </td>
  </tr>
</table>

スクリーンショットは MuseLink の画面で、フォルダ、アドレス、ファイルアクセスの統計はいずれもサンプルデータです。

## 機能

| 機能 | できること |
| --- | --- |
| ファイル権限 | 指定したフォルダとそのサブフォルダ、またはローカルの固定ドライブから許可範囲を選べます。認証情報や機密性の高いシステムパスは標準で保護されます。 |
| ローカルファイルツール | Muse がファイル名で検索し、フォルダの一覧表示、ファイルの読み取り、必要に応じた書き込みやフォルダ作成を行えます。 |
| 制御されたコマンド実行 | 既定ではオフ。オンにすると、許可したプロジェクトのサブフォルダ内で、ワークスペースごとの Windows 書き込み制限付きサンドボックスと3段階のローカル承認ダイアログのもとで、開発ツールや制御された PowerShell/cmd を Muse が実行できます。 |
| 接続方式 | 既定は Tailscale Serve（tailnet 内のみ）。Tailscale Funnel（公開インターネット）や、自分のドメインを使う Cloudflare 名前付きトンネルも選べます。 |
| 専用トークン | 「接続」で Muse の接続手順と専用トークンを生成・コピーでき、「設定 → データ」でトークンのローテーション、失効、ファイルの場所の確認ができます。ログではトークンが自動的に伏せられます。 |
| デスクトップ管理 | ログを時間範囲、結果、範囲、キーワードで絞り込み・検索でき、「設定 → データ」でディスク使用量の確認、ログの消去やエクスポート（`JSONL`/`CSV`）、ローカルファイル索引の管理ができます。起動時のサイレント起動、閉じたときのトレイ最小化、終了時の子プロセスのクリーンな回収に対応し、UI は English / 簡体中文に対応しています。 |

## ダウンロードとインストール

[GitHub Releases](https://github.com/liru55/MuseLink/releases/latest) から Windows x64 版を選んでください。どちらのビルドも WebView2 が必要です。

| ビルド | ダウンロードと起動 |
| --- | --- |
| ポータブル版 | `MuseLink-<version>-windows-x64-portable.zip` をダウンロードし、アーカイブ全体を展開して `muse-connector.exe` を実行します。 |
| インストーラ版 | `MuseLink-<version>-windows-x64-setup.exe` をダウンロードし、インストーラを実行します。 |

同じ Release にある `SHA256SUMS.txt` でダウンロードしたファイルを検証できます。MuseLink の実行ファイルとインストーラは現時点では署名されていないため、Windows が発行元不明の警告を表示することがあります。署名は SignPath Foundation のオープンソース向けプログラムへ申請中で、方針は [Code signing policy](CODE_SIGNING_POLICY.md) にまとめています。

## 使い方ガイド

既定の接続方式では、[Tailscale for Windows](https://tailscale.com/download/windows) をインストールしてサインインしておきます。

1. 「概要」または「接続」で「ガイドを開始」を選びます。
2. 許可するフォルダまたはドライブを選びます。ドライブモードでは利用可能なローカル固定ドライブがすべて既定で選択されているので、メニューで絞り込みます。
3. Muse 用トークンを生成します。ガイドに従って Tailscale にサインインし、接続を開始して入口を確認します（既定では tailnet 内のみ公開）。
4. このコンピュータのデバイス名を保存し、接続手順を Muse に送ります。Muse がその名前でコネクタを作成または更新することを確認したら、Muse から返ってくるセキュリティカードにトークンを貼り付けます。
5. 許可範囲内にある機密性のないファイルを1つ選び、Muse が返す内容を確認します。

複数のコンピュータを接続する場合は、コンピュータごとに異なるデバイス名、専用のコネクタ、専用のトークンを使います。Muse にはデバイス名で指定してください（例：「Laptop で `hello.txt` を探して」）。接続済みデバイスの名前を変えるには、「接続」で新しい名前を保存し、改名手順をコピーして Muse に貼り付けます。Muse から確認が届くと保留状態は解除されます。Muse で新しい名前を確認してから、「接続」で手動で確定することもできます。

ファイルの索引は、権限を初めて保存したあとバックグラウンドで始まります。ローカルデータ、ファイル索引の使用量／再構築、ログの消去／エクスポート、トークンのローテーション／失効は「設定 → データ」で管理します。表示言語、起動時のサイレント起動、閉じたときのトレイ最小化は「設定 → 一般」で設定します。

## アクセスと接続の境界

- **ファイルと機密パスの保護**：Muse のファイル操作は、保存された許可範囲と現在の Windows アカウントの権限に従います。認証情報のディレクトリ（`~/.muse-bridge`、`~/.ssh`、`~/.aws`、`~/.gnupg` など）は既定で除外され、システムフォルダ、スタートアップフォルダ、シェルのプロファイル、`.gitconfig`、アプリ自身のディレクトリは既定で書き込み保護されます。読み取りとアトミックな書き込みは、開いた OS ハンドルを通して検証されます。
- **ワークスペースごとの書き込み制限付きサンドボックス**：ローカルコマンド実行は既定でオフで、「ファイル権限」で有効化できます（有効化後は接続手順を Muse にコピーし直してください）。コマンドは Windows の書き込み制限付きサンドボックス（`CreateRestrictedToken(WRITE_RESTRICTED)` ＋ `JobObject` によるメモリ、プロセス数、タイムアウトの制限）の中で実行され、ワークスペースごとに SHA-256 から導出した一意の SID を使います。書き込みは対象のプロジェクトサブフォルダと、ジョブごとに隔離された一時ディレクトリだけに厳密に制限されます（ドライブのルート直下は拒否され、兄弟フォルダや親フォルダ同士で書き込むことはできません）。内部の環境変数は除去され、サンドボックスの初期化に失敗した場合は、サンドボックスなし実行へ黙ってフォールバックせずに失敗として扱います。
- **3段階のリスクモデルと自動で前面に出る承認ダイアログ**：
  - **自動許可**：標準的な読み取り専用コマンドやプロジェクトのビルド／テストコマンド（`git status`/`diff`/`log`、`cargo test`/`check`、`pnpm build`、`pytest` など）は、邪魔をせずに実行され、短時間で終われば HTTP 200 を直接返します。純粋な読み取り専用の直接コマンドは、ワークスペースの書き込み ACL を一切触りません。
  - **プロジェクト単位のセッション承認**：あるプロジェクトで初めて `powershell`/`cmd` を使う場合、パッケージのインストール／更新、`git push` の場合は、MuseLink のウィンドウを前面に呼び出します（120秒のタイムアウトで既定は拒否）。`GET /agent/v1/exec/<job_id>?wait_ms=20000` のロングポーリングにより、チャットで手動返信しなくても Muse が承認と出力を即座に受け取れます。「一度だけ許可」か「このセッションではこのプロジェクトを許可」（4時間有効、フォルダごとに厳密に範囲を限定、「ファイル権限」の「セッション許可を取り消す」からいつでも取り消し可能）を選べます。
  - **常に1回ごとの確認**：機密パス、親ディレクトリへの遡り（`..`）、強制プッシュ、再帰／強制削除、システム管理ツール、難読化されたスクリプト、`unsandboxed` の要求は、セッション許可を無効化したうえで、常に1回限りの承認が必要です。
- **キルスイッチ、伏せ字、クリーンな終了処理**：コマンド実行の無効化、接続の一時停止、トークンのローテーション／失効を行うと、実行中のコマンドと保留中の承認は直ちにキャンセルされ、子プロセスツリーが終了します。監査ログと実行時ログでは `mfa_` トークンが自動的に伏せられ、「ファイル」または「コマンド実行」で絞り込めます。MuseLink を終了すると、管理下の `Everything.exe`、`cloudflared`、コマンドの子プロセスが Windows JobObject によってクリーンに回収されます。
- **権限の変更と旧版互換**：ファイルを初めて許可した時点では、Muse はその範囲内で検索、読み取り、書き込みができます。選択フォルダへの切り替えでは、以前の許可でカバーされる操作だけが維持されます。フォルダからドライブへの切り替えでは、選択したドライブに対する全操作の確認が必要です。旧版の読み取り専用 File Bridge 設定は、旧 API に対して引き続き有効です。
- **トークンとトンネル**：専用トークンは Muse のセキュリティカードに入力します。アクセスを止めるには接続を一時停止するかトークンを失効させ、ローテーション後はセキュリティカードを更新してください。Cloudflare 名前付きトンネルには、アカウントで利用可能なドメインが必要です。プロバイダの切り替えで公開入口が変わった場合は、Muse 側の URL も更新してください。

## ソースからビルド

Windows、WebView2、Node.js 22.12 以降、pnpm、Rust MSVC ツールチェーン、Visual Studio C++ Build Tools が必要です。リポジトリのルートで次のコマンドを実行すると開発を始められます。

```powershell
pnpm -C muse-connector install --frozen-lockfile
pnpm -C muse-connector tauri dev
```

開発モードでは、ローカル設定が分離され、接続はシミュレーションになります。次のコマンドでフロントエンドのビルド、テストの実行、NSIS インストーラの作成を行います。

```powershell
pnpm -C muse-connector build
cargo test --manifest-path muse-connector/src-tauri/Cargo.toml --locked
pnpm -C muse-connector tauri build --bundles nsis
```

インストーラは `muse-connector/src-tauri/target/release/bundle/nsis/` に出力されます。EXE だけが必要な場合は `pnpm -C muse-connector tauri build --no-bundle` を実行すると、`muse-connector/src-tauri/target/release/muse-connector.exe` が生成されます。

## コミュニティ

このプロジェクトは、共有と議論の場である [LINUX DO](https://linux.do/) コミュニティへのリンクと謝意を示しています。公開可能なバグ報告、互換性のフィードバック、機能の提案は GitHub Issues から歓迎します。

## ライセンスと謝辞

MuseLink は [MIT License](./LICENSE) のもとでオープンソースとして公開されています。旧版のファイル API は [muse-file-bridge](https://github.com/TTNAN/muse-file-bridge) v0.3 プロトコルに基づいています。サードパーティのライセンスと同梱バイナリの告知は [THIRD_PARTY_NOTICES.md](./THIRD_PARTY_NOTICES.md) を参照してください。
