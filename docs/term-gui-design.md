# ターミナル / GUI 操作拡張 設計ドキュメント

状態: リル合意済み（2026-11-29）
リリース: `v0.2.1-cocoa.4` としてリリース済み（2026-11-29、タグ先端コミット `dba4251`、Release: https://github.com/liru55/MuseLink/releases/tag/v0.2.1-cocoa.4 ）。リルの判断で実機検証はリリース後とし、ConPTY 実セッションと BlueStacks 等の GDI キャプチャの実機確認は別途必要（`docs/term-gui-verification.md` 参照）。
対象ブランチ: `feature/term-gui`（起点: `cocoa/custom-on-v0.2.1`）
対象: MuseLink フォーク（GitHub: liru55/MuseLink）の `/agent/v1` API 拡張

## 目的

MuseLink の橋に、次の2つの「手」を足す。

1. **ターミナル**: PTY 付きの対話ターミナルを `/agent/v1` 越しに扱えるようにする。
   一回限りのコマンド実行である既存 `exec` とは違い、セッションを張って対話的に操作できる「ちゃんとしたターミナル」の形にする。
2. **GUI 操作**: 画面のスクリーンショット取得と、マウス・キーボード入力を `/agent/v1` 越しに行えるようにする。
   BlueStacks のような「画面でしか触れないアプリ」を操作できることが狙い。

公開範囲は従来どおり tailnet 内のみ（Tailscale Serve がデフォルト。Funnel は明示選択のみ＋強い警告）。
ターミナルと GUI 操作はどちらも危険度が高いため、既存の前提（トークンファイルの所有者のみ ACL、初期共有フォルダーは空、GUI は日本語）は弱めない。

## 共通の安全設計

- ターミナルと GUI は、それぞれ独立した有効化スイッチ（`terminal_enabled` / `gui_enabled`）を持つ。
  どちらも**既定はオフ**。
- 有効化は **PC 側のローカル UI からのみ**行える。
  API 越しにオンにすることはできない。
- 無効のとき、各エンドポイントは `403` を返し、エラー文字列はターミナルが `term_disabled`、GUI が `gui_disabled` とする（既存 `exec` の `exec_disabled` と同じ流儀）。
- 認証は既存の agent-token をそのまま使う。
  新しいトークンは作らない。
- セッションの開始は**毎回承認**とする。
  既存 `exec` の「プロジェクトセッション免除（AllowSession）」はターミナル / GUI には適用しない。
  理由は、対話セッションや画面操作は、開始後に何が行われるかを事前に判定できないため。
- 監査ログにセッションの開始と終了を記録する。
- PC 側からいつでもセッションを強制終了できる。

## 機能1: ターミナル（段階1）

### API 形（REST、既存 `exec` の形に揃える。WebSocket は初版では入れない）

| メソッド | パス | 役割 |
| --- | --- | --- |
| POST | `/agent/v1/term/sessions` | セッション開始。`root`、`cwd`、`shell`（任意）、`cols`、`rows` を受け取る |
| GET | `/agent/v1/term/sessions/{id}?since_seq=N` | 出力取得。連番（seq）付きチャンクで返し、`since_seq` 以降を返す。取りこぼしと再接続に耐える形にする |
| POST | `/agent/v1/term/sessions/{id}/input` | 入力送信。本文は base64。Ctrl+C 等の制御文字もそのまま通す |
| POST | `/agent/v1/term/sessions/{id}/resize` | リサイズ。`cols` と `rows` を受け取る |
| DELETE | `/agent/v1/term/sessions/{id}` | 終了。プロセスツリーごと落とす |

### 承認の流れ

1. クライアントが `POST /term/sessions` を送る。
2. PC 側に承認ダイアログを出す。
   シェル（解決された実コマンドライン）と作業フォルダーを明示する。
3. 承認されればセッションを開始し、セッション ID を返す。
   拒否・承認期限切れの場合はセッションを作らない。
4. 開始後のキー入力ごとには承認を求めない（対話が成立しなくなるため）。
   代わりに下記の寿命制限と監査ログで締める。

### セッションの寿命

- アイドル **30分** で自動終了する。
- 最大継続時間は **8時間**（定数 `TERM_MAX_LIFETIME`、段階1b で確定）。
- 寿命の判定は純粋関数 `lifetime_expiry` として切り出し、単体テストで担保する。
  執行はランタイムのジャニタースレッド（20秒間隔）とアクセス時の prune の両方で行う。
- PC 側の画面・トレイから強制終了できる。

### 既定シェル: Windows Terminal の既定プロファイルに従う

既定シェルは PowerShell 固定にしない（2026-11-29 リル確定）。

解決手順:

1. Windows Terminal の `settings.json`（`%LOCALAPPDATA%\Packages\Microsoft.WindowsTerminal_8wekyb3d8bbwe\LocalState\settings.json`、安定版以外のパッケージ名も候補に入れる）を読む。
2. `defaultProfile` の GUID を取得し、`profiles.list` から一致するプロファイルを探す。
3. そのプロファイルの `commandline`（無ければ `source` から導かれる既定コマンド）を起動コマンドとして使う。
   `startingDirectory` は API の `cwd` 指定が優先し、プロファイル側は使わない。
4. **フォールバック**: `settings.json` が無い、読めない、`defaultProfile` が解決できない場合は **PowerShell**（`powershell.exe`）を使う。
   フォールバックしたことは承認ダイアログの表示と監査ログで分かるようにする。
5. API で `shell` を明示した場合はそちらを優先するが、承認ダイアログには必ず解決後の実コマンドラインを表示する。

### Windows 実装の見通し

- ConPTY を使う。
  `CreatePseudoConsole` で疑似コンソールを作り、`PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE` を指定して `CreateProcessW` でシェルを起動する。
  入出力は匿名パイプで読み書きする。
- 実装は既存コードの流儀に合わせ、`windows-sys` で直接叩く。
  既存依存（`windows-sys` 0.61）に必要な feature（`Win32_System_Console` 等）を足す範囲で済ませる。
- 出力は専用スレッドで読み、連番付きチャンクとしてリングバッファに保持する（保持量に上限を設ける）。
- 終了時は Job Object でプロセスツリーごと落とす（既存 `exec` のサンドボックス実装にある Job Object の知見を再利用する）。

### サンドボックスについて

初版のターミナルは**サンドボックスなし**とする。
対話ターミナルは既存 `exec` の書き込み制限サンドボックス（制限付きトークン）と相性が悪いためで、その代わり「開始は毎回承認」を必須とする。
この前提は承認ダイアログと本ドキュメントの両方で明示する。

## 機能2: GUI 操作（段階2、実装済み）

### API 形（案）

| メソッド | パス | 役割 |
| --- | --- | --- |
| POST | `/agent/v1/gui/sessions` | 操作セッション開始（毎回承認）。`202 awaiting_approval` を返す |
| GET | `/agent/v1/gui/sessions/{id}` | セッション状態取得 |
| GET | `/agent/v1/gui/sessions/{id}/screenshot` | スクリーンショット取得。PNG（base64）と実解像度・仮想画面の原点・取得時刻を返す。全ピクセル同一色らしい場合は `possibly_blank: true` を付ける |
| POST | `/agent/v1/gui/sessions/{id}/input` | 入力イベント列（`mouse_move` / `mouse_click` / `wheel` / `key` / `text`）。座標はスクリーンショットのピクセル座標で指定する |
| DELETE | `/agent/v1/gui/sessions/{id}` | セッション終了 |

### セッションの寿命とプライバシー

- 開始は毎回承認。
- **アイドル5分、最大15分**で自動終了する（2026-11-29 リル確定）。
- セッション中は PC 側のトレイと画面に「操作中」だと分かる表示を出し、PC 側から即終了できる。
- **スクリーンショットは PC 側に保存しない**。
  メモリ上だけで返し、ファイルに残さない（2026-11-29 リル確定）。

### Windows 実装の見通しと既知のリスク

- 入力は `SendInput`（`windows-sys` の `Win32_UI_Input_KeyboardAndMouse`）を使う。
  マウス絶対座標は `MOUSEEVENTF_ABSOLUTE | VIRTUALDESK` で仮想画面全体に対して正規化し、`text` は `KEYEVENTF_UNICODE` で送る。
  入力イベントの検証と SendInput レコード列への変換は純粋関数 `plan_events` として切り出し、単体テストで担保する。
- スクリーンショットは要注意。
  単純な GDI `BitBlt` では、BlueStacks のような GPU 描画の画面が真っ黒になる可能性がある。
  実装上の差し替え境界: キャプチャは `gui_runtime.rs` の `capture_virtual_screen_gdi`（第一実装は GDI）だけに閉じ込め、`GuiBackend` トレイト越しにセッション層と分離してある。
  BlueStacks の実画面が GDI で映るかの**スパイク確認**は実機でしか判定できないため、`docs/term-gui-verification.md` の最重要項目として残す。
  真っ黒な場合は、この関数の中身だけを Windows Graphics Capture に差し替える（セッション／API／承認の各層は変更不要）。
  また、全ピクセル同一色を検出する簡易ヒューリスティクスで `possibly_blank` を返し、真っ黒な取得を成功と偽らない。
- PNG 化は純粋 Rust の `png` クレートを使う（システムライブラリ不要、メモリ上だけで生成できるため）。
- 管理者権限のウィンドウは、MuseLink が管理者で動いていない限り操作できない。
  これは仕様として受け入れ、MuseLink 自体を常時管理者権限で動かすことはしない。
- ロック画面とセキュアデスクトップは対象外。

## 段階分け

- **段階0**: 本ドキュメントによる設計合意（完了、2026-11-29）。
- **段階1**: ターミナル。
  - 1a（足場）: 設定スイッチ（`terminal_enabled` / `gui_enabled`、既定オフ）、capabilities への `term` / `gui` 掲載（有効時のみ）、term エンドポイントのスタブ（無効時 403 `term_disabled`、有効時 501）。
  - 1b（本実装、完了）: ConPTY セッション基盤、承認フロー接続、出力チャンクと `since_seq`、リサイズ、寿命管理、監査ログ、Windows Terminal 既定プロファイル解決、Tauri 側の有効化 UI と承認ダイアログ。
    実装メモ: 承認基盤は ExecRuntime の部品（`AuditSink`、`ApprovalEvent`、TTL 120秒、prune-on-access の期限切れ処理）を再利用しつつ、承認ストア自体は term 専用に持つ。
    ExecRuntime の承認は `ValidatedExec` とワーカー起動に密結合しており、直接流用すると exec の挙動を変えてしまうため。
    term では `AllowSession` を `AllowOnce` に読み替え、セッション免除は一切作らない。
    出力取得には任意の `wait_ms` ロングポール（上限は exec と同じ 25 秒）も付けた。
    未検証: ConPTY 実セッションの疎通は Windows 実機 / CI での確認が必要（本開発環境では Windows バイナリを実行できない）。
- **段階2**: GUI 操作（本実装、完了）。
  GUI セッション基盤（`core/gui_runtime.rs`）、承認フロー接続（term と同じく専用ストア＋ exec の部品再利用、セッション免除なし）、GDI スクリーンショット（メモリ上のみ、PNG base64、`possibly_blank` 検出付き）、`SendInput` 入力、寿命管理（アイドル5分／最大15分）、監査ログ、Tauri 側の有効化 UI と承認ダイアログを実装した。
  セッション状態エラーの契約は、未知の ID が `404`、終端状態が `410`、承認待ちが `409` で統一した。
  未検証: BlueStacks を含む実画面のキャプチャ可否と入力の反映は Windows 実機での確認が必要（`docs/term-gui-verification.md`）。
  当初計画の「冒頭のスパイク確認」は、実機なしでは実施できないためチェックリスト側に移した。
- **段階3**: 磨き込みとコネクタ拡張。
  - コネクタ拡張（完了、2026-11-29）: 利用側コネクタ「Muse 本機ファイル - DESKTOP-JO83T0N」（`custom.desktop-jo83t0n`、本リポジトリ管理外）の `bin/client.py` に `term-create` / `term-output` / `term-input` / `term-resize` / `term-close` と `gui-create` / `gui-status` / `gui-close` / `gui-screenshot` / `gui-input` を追加し、`CONNECTOR.md` に使い方・承認・有効化の前提と現在の未稼働状態（実機は v0.2.1-cocoa.3 のため、新ビルド導入と PC 側での有効化が終わるまで `term_disabled` / `gui_disabled` 相当）を明記した。
    クライアントは実装済み API の形に厳密に合わせ、検証はローカルのモック輸送テストで完結させた（実機への接続はしていない）。
    既存のファイル系コマンドの挙動は変更していない。
  - 残り: ウィンドウ単位のキャプチャとフォーカス等の磨き込みと、実機検証（`docs/term-gui-verification.md`）。
    実機への新ビルド導入と PC 側での有効化も未実施。

## 壊さないもの

- 既存のファイル系 API（`roots`、`locations/desktop`、`search`、`list`、`read`、`write`、`mkdir`）の挙動は変えない。
- 既存 `exec` の挙動と承認ポリシーは変えない。
- 前提5点（Tailscale Serve デフォルト、Funnel は明示選択のみ＋強い警告、トークンファイルの所有者のみ ACL、初期共有フォルダーは空、GUI は日本語）を弱めない。
