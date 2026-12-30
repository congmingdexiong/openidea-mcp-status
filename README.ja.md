# MCP Status — OpenIDEA プラグイン（OpenCode 専用）

[English](README.md) | [简体中文](README.zh-CN.md) | 日本語

**OpenCode 専用プラグインです。** このプラグインは [OpenCode](https://opencode.ai/docs/) 専用に作られており、`opencode` CLI とローカルサービスに問い合わせて MCP の接続状態とセッションの準備状態を表示します。他のツールやエージェントの MCP サーバーを読み取ったり管理したりすることはなく、OpenCode がインストールされていない環境では何も行いません。

**OpenCode v1 と v2 の両方に対応。** プラグインは `opencode --version`（10 分間キャッシュ）を実行してプローブを調整します：v2 ではバックグラウンドサービス API（`opencode api GET /api/...`）を読み取り、修復には `opencode reload` / `opencode service restart` を使います。v1 にはバックグラウンドサービス API もこれらのコマンドもないため、準備状態は `opencode mcp list` の結果から導き、修復案内は「OpenCode セッションを再起動（または `opencode serve` を再実行）」に置き換わり、存在しないコマンドへ誘導しません。CLI が古くて確認できない場合は、バナーにアップグレード方法（`opencode upgrade`）を表示します。実行時の一時接続/切断ボタンと「リクエスト内容」パネルは OpenCode v2 の実験的 API を使うため、v1 では表示されず、これらの機能には v2 が必要であることを示す通知がパネルに表示されます。

OpenIDEA の右サイドバーに **OpenCode セッションの準備状態（READY / 読み込み中 / ビジー / 未準備）** と **各 MCP サーバーの接続状態** を表示し、失敗時の診断とワンクリック修復案内を提供します。

- 上部バナーで OpenCode に質問できるかどうかを表示：`READY · 質問できます` / `LOADING · 設定を読み込み中…` / `BUSY · このプロジェクトのセッションが応答中` / `NOT READY · OpenCode サービスが未準備`
- その下に各 MCP サーバーの接続状態、エラー詳細、修復手順、自動更新を表示。OpenCode v2 では各カードに**一時切断 / 一時接続**ボタンもあり、今回の実行中のみ有効で設定ファイルは変更せず、再起動または再読み込みで設定状態に戻ります
- **リクエスト内容**パネルは、このプロジェクトでアクティブまたは最新のセッションの**直近 10 件の質問**（submit で送信したメッセージ、新しい順）を表示し、各質問の下に対応するモデルリクエスト（provider step、ツール呼び出しで 1 回の送信から複数回発生することがあります）を展開できます：各モデルリクエストについて対応するユーザーの質問、サーバーへ送信した合計 tokens、システムプロンプト/ツール定義/会話コンテキストなどの内訳、モデル出力、キャッシュヒットを表示し、MCP 内容を含むリクエストには `MCP` マークと対象サーバー/ツールを表示します。下の折りたたみから現在のシステムプロンプトとツール定義の原文（`core/mcp-guidance` に含まれる MCP サーバー一覧を含む）も確認できます。まだリクエストがない空のセッションでは次のリクエストのベースラインを表示します。実行時の切断は**新しく作成したセッションにのみ**反映され、既に開いているセッションには古い指示が残ります（パネルに明示）。新しいセッションで質問し直してから確認すると、切断した MCP が消え残りが残っていることを確認できます
- 既定では **10 分ごと**に自動チェックします。「更新」または「再チェック」を押すと即時に確認できます。未準備の間（および修復アクションの後）は数秒ごとに再確認し、ウィンドウにフォーカスが戻ったとき前回の確認が古ければ即座に再プローブします
- パネル UI は**中国語・英語・日本語**に対応：パネル上部のセレクターで表示言語を切り替えられ、選択は記憶されて次回起動時にも引き継がれます（いつでも変更可能）

### 実行時の「一時切断 / 一時接続」の適用範囲

**現在の OpenCode バックグラウンドサービス × 現在のプロジェクトディレクトリ** に対する実行時スイッチであり、特定の session には紐づかず、設定ファイルも変更しません。パネル内の「一時切断 / 一時接続の適用範囲」からもいつでも確認できます：

| 範囲 | 影響 |
| --- | --- |
| 同じプロジェクトディレクトリで後から作成する task/session（OpenIDEA またはターミナルの通常の `opencode`） | 影響あり。この MCP の指示・ツールを含まなくなります |
| クリック前に開いていた session（OpenIDEA またはターミナル） | 新しいセッションを作るまで古い指示が残る場合があります |
| 他のプロジェクトディレクトリ | 影響なし（`location[directory]` で区別） |
| `opencode --standalone` または別の server に接続したセッション | 影響なし |
| OpenCode の設定ファイル | 変更しません |
| OpenIDEA のウィンドウを閉じて開き直す | 元に戻りません（バックグラウンドサービスが動き続けます） |
| 「接続」をクリック、`opencode reload`、バックグラウンドサービスまたは OpenCode の再起動 | 設定状態に戻ります |

## 前提条件

| 依存 | 内容 |
| --- | --- |
| OpenIDEA | `0.1.63` 以上（プラグイン API `^1.26`） |
| OpenCode | `opencode` がインストールされ `PATH` に含まれていること（[OpenCode のインストール](https://opencode.ai/docs/)） |
| Rust（再ビルド時のみ） | `wasm32-wasip2` ターゲットが必要。**インストールには不要** — リポジトリにビルド済みの `dist/plugin.wasm` が含まれています |

## インストール

### マーケットプレイスから（推奨）

OpenIDEA の **設定 → プラグイン → 利用可能** を開き、`mcp` または `MCP Status`（ID：`congmingdexiong.mcp-status`、パブリッシャー：`congmingdexiong`）を検索して「インストール」をクリックします。

### ワンコマンドインストール（PowerShell）

**Windows PowerShell** で次を実行します：

```powershell
irm https://raw.githubusercontent.com/congmingdexiong/openidea-mcp-status/main/install.ps1 | iex
```

スクリプトは以下を行います：
1. 本リポジトリを `%USERPROFILE%\.config\openidea\plugins\mcp-status` にクローン
2. そのパスを `%APPDATA%\ai.l0ng.openidea\plugins\links.json` に登録（OpenIDEA の「Linked 開発プラグイン」機能）
3. OpenIDEA の再起動を促す

OpenIDEA を再起動したら、右サイドバーの **「MCP 状態」** パネルを開きます（またはステータスバーの `MCP 状態` をクリック）。初回利用時に権限確認が表示されます：
- `process:opencode` を許可（`opencode mcp list`、読み取り専用の `opencode api GET ...`、および**一時切断 / 一時接続**をクリックしたときのみ実行される `opencode api POST /api/experimental/mcp/{server}/connect|disconnect` に使用）
- `project.read` を許可（現在のプロジェクトのルートパスの取得に使用）

確認ダイアログでは、ローカルの `opencode` 実行ファイル（通常は `opencode.CMD` または `node_modules\@opencode\cli\bin\opencode.exe`）を選択してください。キャンセルした場合は **設定 → プラグイン → MCP Status → 権限** から再許可できます。

### 手動インストール（同等の手順）

1. リポジトリをクローン：
   ```powershell
   git clone https://github.com/congmingdexiong/openidea-mcp-status.git "$env:USERPROFILE\.config\openidea\plugins\mcp-status"
   ```
2. `%APPDATA%\ai.l0ng.openidea\plugins\links.json` を編集し、上記パスを `paths` 配列に追加（スラッシュは `/` を使用）：
   ```json
   {
     "paths": [
       "C:/Users/<ユーザー名>/.config/openidea/plugins/mcp-status"
     ]
   }
   ```
3. OpenIDEA を再起動し、パネルを開いて権限を許可します。

### アンインストール

`links.json` の `paths` から該当パスを削除し、クローンしたディレクトリを削除します。マーケットプレイスからインストールした場合は **設定 → プラグイン → インストール済み** からアンインストールします。

## 権限について（各機能を要求する理由）

本プラグインは OpenIDEA に以下の権限を要求します。いずれも OpenCode の状態表示と言語選択の記憶のみに使用され、ネットワークアクセス・ファイル書き込み・認証情報の読み取りは行いません。

| 権限 | 用途 | 実行する固定コマンド |
| --- | --- | --- |
| `process:opencode` | OpenCode の MCP 接続状態・セッション準備状態・リクエスト内容を読み取り、実行時の MCP 一時切り替えを行う | `opencode --version`（v1/v2 の判定）、`opencode mcp list`、`opencode debug config`、`opencode api GET /api/info`、`/api/config`、`/api/mcp`（プロジェクト位置）、`/api/session/active`、`/api/session/{id}`、`/api/session?limit=10&order=desc&directory=...`、`/api/experimental/session/{id}/context/usage?includeText=true`（v2 のみ）。修復または一時切り替え操作を実行した場合のみ `opencode reload`、`opencode service restart`、`opencode api POST /api/experimental/mcp/{server}/connect|disconnect` を実行し（v2 のみ、v1 ではセッション再起動を案内）、再認証時は統合ターミナルで `opencode mcp auth <server>` を開き、利用者が手動で認証を完了します |
| `project.read` | 現在のプロジェクトのルートパスを取得し、上記コマンドの作業ディレクトリをそのプロジェクトに設定してプロジェクト単位でセッションを照合する | プロジェクト内のファイル内容は読み取りません |
| `storage` | パネルで選択した表示言語（中文 / English / 日本語）を記憶する | なし |

> **OpenIDEA が表示する「高リスク」警告について：** OpenIDEA は `process:<プログラム>` 権限をすべて高リスクとし、固定文言「`<プログラム>` を実行 — このコンピューター上で任意のコードを実行するのと同等」を表示します。これは外部プログラムを起動するすべてのプラグインに対するホスト側の固定警告であり、プラグイン側でリスク等級を下げることはできません。本プラグインは上記の固定された `opencode` コマンドのみを実行し、任意のコマンドは実行せず、プロジェクトへの書き込みも行いません。ソースコードは MIT ライセンスで公開されています。

本プラグインは `network:` 権限を一切要求しません。コマンド引数はすべて固定リテラル、または `opencode mcp list` から取得したホワイトリスト済みのサーバー名のみで、ユーザー入力の連結は行いません。`GITHUB_PERSONAL_ACCESS_TOKEN` などの環境変数の内容を読み取ったり送信したりすることもありません。

**「解決方法を検索」ボタンについて（外部サイトを開く唯一の操作）：** 利用者がクリックした場合にのみ、システムブラウザで `https://www.bing.com/search?q=...` を開きます。検索語は **固定の汎用キーワード** 群（例：`opencode mcp server connection refused troubleshooting`）から大まかなエラー種別に応じて選択され、MCP サーバー名、CLI エラー原文、プライベートなエンドポイント URL、トークン、ローカル設定などは **一切含まれません**。クリック後、プラグインは送信されるキーワードと遷移先（Bing）を明示します。プラグイン自体はネットワークリクエストを送信せず、ブラウザの内容も読み取りません。

## READY（準備完了）の判定方法

パネルは許可済みの `opencode` 実行ファイルを使って、次のコマンドを組み合わせて判定します（POST コマンドは一時切り替えボタンを押したときのみ実行されます）：

| コマンド | 役割 |
| --- | --- |
| `opencode api GET /api/info` | バックグラウンドサービスが稼働中か |
| `opencode api GET /api/config` | 設定ファイルの読み込みが完了したか |
| `opencode api GET /api/mcp?location[directory]=...` | このプロジェクトで `pending`（初期化中）の MCP が残っているか |
| `opencode api GET /api/session/active` | セッションが応答を生成中か |
| `opencode api GET /api/session/{id}` | アクティブなセッションがどのプロジェクトに属するか（OpenCode 2.7 のアクティブ一覧にはディレクトリが含まれないため ID で照会し、同じプロジェクトのセッションだけを BUSY と判定します） |
| `opencode api GET /api/session?limit=10&order=desc&directory=...` | アクティブなセッションがないとき、このプロジェクトの最新セッションを探す（「リクエスト内容」用。`opencode-mem-capture` などの内部キャプチャセッションは除外） |
| `opencode api GET /api/experimental/session/{id}/context/usage?includeText=true` | 「リクエスト内容」パネル：直近 10 件のリクエストの token 内訳、システムプロンプト、ツール定義、MCP 内容、トークン数 |
| `opencode api POST /api/experimental/mcp/{server}/disconnect` または `/connect` | このプロジェクトの実行時一時切り替え。設定は変更せず、再起動/再読み込みで戻り、後に作成したセッションのみに反映されます |
| `opencode mcp list` | 各 MCP サーバーの接続状態とエラー詳細 |

- サービス稼働中 + 設定読み込み完了 + `pending` の MCP なし + セッションが待機状態 → **READY · 質問できます**
- `pending` の MCP あり、または設定が未読み込み → **LOADING**（設定未完了によるエラーを避けるため、質問は待ってください）
- このプロジェクトのセッションが生成中 → **BUSY**
- サービス利用不可 → **NOT READY**

> 補足：ある MCP が `failed`（例：ローカルの Chrome 拡張ブリッジが起動していない）と表示されても READY はブロックされず、ヒントとして表示されるだけで質問には影響しません。

## ソースから再ビルド（任意）

リポジトリに `dist/plugin.wasm` が含まれているため、通常はビルド不要です。変更後に再ビルドする場合：

```powershell
rustup target add wasm32-wasip2
cargo test
cargo build --release --target wasm32-wasip2
Copy-Item target\wasm32-wasip2\release\openidea_plugin_mcp_status.wasm dist\plugin.wasm -Force
```

プラグインファイルの変更は OpenIDEA が自動的にホットリロードします。反映されない場合は OpenIDEA を再起動してください。

## ディレクトリ構成

```
plugin.toml            プラグイン マニフェスト（ID、名前、権限、ビュー、ステータスバー）
dist/plugin.wasm       ビルド済み WebAssembly プラグイン
web/index.html         右サイドバー パネル UI
src/lib.rs             プラグイン ロジック（Rust）
Cargo.toml / Cargo.lock
vendor/openidea-plugin OpenIDEA プラグイン SDK
icon.svg / icon_dark.svg / view.svg
install.ps1            Windows ワンライン インストーラー
README.md              英語 README
README.zh-CN.md        中国語 README
README.ja.md           日本語 README（本ファイル）
```
