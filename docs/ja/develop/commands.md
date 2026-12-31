# 開発コマンド一覧

正本は各 `Cargo.toml` と `scripts/`。本書は頻用コマンドのみ抜粋する。
Node.js / Bun への依存はない。

## 基本（全体）

| 用途 | コマンド |
| --- | --- |
| 構文チェック | `cargo check --quiet` |
| 警告チェック | `cargo check --all-targets` |
| Lint | `cargo clippy --all-targets -- -D warnings` |
| Format | `cargo fmt --all` |
| Format チェック | `cargo fmt --all -- --check` |
| テスト | `cargo test -j 4` （`-j 4` 必須） |
| 対象を絞ったテスト | `cargo test -j 4 <test_name>` |
| クレート単位のテスト | `cargo test -p flequit-core -j 4` |
| 依存方向・cfg 隔離の検証 | `./scripts/check-crate-deps.sh` |

> `cargo test` は必ず `-j 4` でワーカー数を制限する。SQLite のテスト DB 競合と
> メモリ枯渇を避けるため。

> Windows では `CARGO_INCREMENTAL=0` を付ける。インクリメンタルディレクトリの
> 書き込みが拒否されると rustc が `STATUS_STACK_BUFFER_OVERRUN` で落ちる。

## アプリの実行

| 用途 | コマンド |
| --- | --- |
| デスクトップ実行 | `cargo run -p flequit-app` |
| ログレベル指定 | `RUST_LOG=debug cargo run -p flequit-app` |
| リリースビルド | `cargo build --release -p flequit-app` |

> アプリの起動はユーザーが行っている場合がある。エージェントが実行する前に確認すること。

## UI（Slint）

| 用途 | コマンド |
| --- | --- |
| 単一 `.slint` のライブプレビュー | `slint-viewer crates/client/flequit-ui/ui/views/task-list/task-list.slint` |
| `slint-viewer` の導入 | `cargo install slint-viewer` |

## 国際化 (i18n)

| 用途 | コマンド |
| --- | --- |
| 抽出ツールの導入 | `cargo install slint-tr-extractor` |
| `.pot` 再生成 | `./scripts/extract-ui-pot.sh` |
| `.po` へのマージ | `msgmerge --update i18n/ja/LC_MESSAGES/flequit-ui.po i18n/flequit-ui.pot` |
| 未翻訳の確認 | `msgfmt --statistics -o /dev/null i18n/ja/LC_MESSAGES/flequit-ui.po` |

`slint-tr-extractor` は参照を `ファイル:行` で書き、行番号を落とすオプションを持たない。
`extract-ui-pot.sh` は抽出のあと参照コメントから行番号だけを除く。
空行の追加でテンプレートが変わらないようにするため。CI も同じスクリプトを使う。

翻訳は `cargo build` 時に実行ファイルへバンドルされる。個別のビルド手順は不要。

## テスト事前準備

```bash
./scripts/test-prepare.sh          # 下記をまとめて実行
./scripts/test-prepare.sh automerge  # Automerge 用テストディレクトリ作成
./scripts/test-prepare.sh db         # SQLite テスト DB 準備
./scripts/test-prepare.sh db --force # SQLite テスト DB を作り直す
```

SQLite テスト DB のマイグレーションは以下でも実行できる。

```bash
cargo run -p flequit-infrastructure-sqlite --bin migration_runner -- .tmp/tests/test_database.db
```

## 同期サーバ

手元で動かすには、設定ファイル `flequit-server.toml` を用意する（相対パスは設定ファイルのフォルダから数える。
SQLite の接続先だけは、起動したフォルダから数える）。

```toml
public_url = "http://127.0.0.1:8080"   # 公開するときは https://
listen = "127.0.0.1:8080"
database_url = "sqlite://server.db"    # または database_url_file に、接続先を書いたファイル
storage_key_file = "storage.key"
registration = "invite"                # open / invite / closed
content = "readable"                   # 運営者が中身を読める readable（既定）/ 読めない sealed
web = "web"                            # ブラウザの画面のフォルダ。無ければブラウザからは使えない（readable だけ）
storage_limit_mb = 1024                # 1 人が保存できる量（MB）。書かなければ無制限（既定）
```

| 用途 | コマンド（`cargo run -p flequit-server --` に続けて書く） |
| --- | --- |
| 保存時の鍵を作る | `generate-key storage.key` |
| 起動 | `serve` |
| 登録の招待コードを作る | `invite` |
| パスワードの再設定の URL を作る | `reset-password {メールアドレス}` |
| アカウント、保存している量、ログイン方法の一覧 | `accounts` |
| アカウントのすべての端末をサインアウトさせる | `sign-out {メールアドレス・IdP での名前・ID}` |
| アカウントを、所有するデータごと消す（元に戻せない） | `delete-account {メールアドレス・IdP での名前・ID}`。ほかの人が参加しているプロジェクトも消すときは `--with-shared-projects` |
| バックアップから戻した後、起動の前に 1 度だけ | `after-restore` |

- 設定ファイルの場所は `--config` で変える
- `web` には、[Web ビルド](#web-ビルド) で作ったものを含む `web/` フォルダを指定する。画面は `{public_url}/app/`。中身を入れ替えたら
  サーバを起動し直す
- `storage_limit_mb` は、プロジェクトの所有者ごとに効く。数え方は
  [`server-sync.md`](design/data/server-sync.md)「保存量の上限」
- `content` は使い始めた後でも変えられる（次の項）
- PostgreSQL を使う実行ファイルは `--features postgres` を付けてビルドする

### コンテナで動かす

`deploy/server/` に、画面のファイルも入ったイメージの定義と、TLS の証明書を自動で取る Caddy を前に置いた構成がある。
Docker（Compose 付き）と、サーバを指すドメイン名が要る。80 番と 443 番を外から届くようにしておく。
イメージは `ghcr.io/varubogu/flequit-server`（x86_64 用）。**まだ 1 つも公開していないので**、最初の公開までは
`docker compose pull` を `docker compose build` に読み替え、リポジトリから作る。ARM のコンピュータでも同じ（未確認）。
作るときは、画面のコンパイルに約 8 GB のメモリが要る。

```bash
cd deploy/server
echo "FLEQUIT_DOMAIN=sync.example.com" > .env
cp config/flequit-server.example.toml config/flequit-server.toml   # public_url を同じドメインにする
docker compose pull
docker compose run --rm --no-deps server generate-key /keys/storage.key   # 初めの 1 度だけ
docker compose up -d
docker compose exec server flequit-server invite                   # 管理者のコマンドはどれもこの形
```

| 場所（コンテナの中） | 中身 |
| --- | --- |
| `/etc/flequit` | 設定ファイルと IdP の秘密。手元の `config/` を読み取り専用で見せる |
| `/data`（ボリューム `data`） | SQLite のデータベース |
| `/keys`（ボリューム `keys`） | 保存時の鍵。データの写しに混ざらないよう分けてある |

- サーバはユーザー 65532 で動く。`config/` に置く秘密のファイルは、このユーザーが読めるようにする
  （`sudo chown 65532 google.secret && sudo chmod 400 google.secret`）
- 設定を変えたら `docker compose restart server`
- 新しい版にする: リポジトリを更新し、`docker compose pull` と `docker compose up -d`。表の更新は起動のときに行う
- 版を固定する: `.env` に `FLEQUIT_VERSION=0.1.0` のように書く。書かなければ `latest`（最新の正式版）
- `docker compose down` ではデータは残る。**`--volumes` を付けると、データも鍵も消える**
- PostgreSQL を使う: イメージは対応済み。接続先を書いたファイルを `config/` に置き、`database_url` の代わりに
  `database_url_file` を書く
- すでに中継があるときは、`server` に `ports: ["127.0.0.1:8080:8080"]` を足し、`docker compose up -d server` で
  サーバだけを起動する。中継の設定は「前段に中継を置く」
- 平文の `http` ではコンテナのサーバは起動しない。手元で試すだけなら `cargo run` を使う

バックアップ（SQLite）。鍵は初めに 1 度、別の場所へ写しておく。鍵が無いとデータベースは開けない。
ファイルの持ち主ごと残すため、`tar` にまとめる。

```bash
docker compose cp server:/keys/storage.key ./storage.key
docker compose stop server
docker run --rm -v flequit_data:/data busybox tar -C /data -c . > data.tar
docker compose start server
```

戻すときは、サーバを止め、**今のデータを消して**入れ替え、`after-restore` を済ませてから起動する。

```bash
docker compose stop server
docker run --rm -i -v flequit_data:/data busybox sh -c 'rm -rf /data/* && tar -C /data -x' < data.tar
docker compose run --rm --no-deps server after-restore
docker compose start server
```

イメージのテストは、リポジトリの一番上のフォルダで行う。CI では、イメージの作り方を変えた PR と、
版のタグを push したときに走る。

```bash
docker build -f deploy/server/Dockerfile -t flequit-server .
./scripts/test-server-container.sh
```

イメージを公開するのは、版のタグを push したときだけ（PR のマージや手動の実行では公開しない）。CI がイメージを作り、
テストに通ったものを、版の番号と `latest` の名前で送る。`v0.2.0-beta.1` のような試験版は `latest` にしない。

```bash
# 先に Cargo.toml の workspace の version を上げて main に入れておく。タグと違うと CI が止まる
git tag v0.1.0 && git push origin v0.1.0
```

初めて公開した後に 1 度だけ、GitHub のパッケージの設定（Package settings）で公開範囲を Public にする。初めは非公開で、
そのままでは他の人が取得できない。**Public にすると、非公開には戻せない**。

### 外部のログインとパスキー

設定ファイルに、使う IdP を並べる。仕組みは [`external-login.md`](design/data/external-login.md)。

```toml
password_login = true                  # false でパスワードでの登録とログインを閉じる（IdP が要る）

[[providers]]
kind = "oidc"                          # OpenID Connect（Google、Keycloak、Authentik 等）
name = "google"                        # URL に使う。英小文字・数字・ハイフン。後から変えない
label = "Google"                       # ボタンの名前
issuer = "https://accounts.google.com" # IdP の示す issuer と 1 文字も違わないこと
client_id = "…"
client_secret_file = "google.secret"
open_registration = false              # true で、この IdP の人は招待なしで登録できる

[[providers]]
kind = "github"
name = "github"
label = "GitHub"
client_id = "…"
client_secret_file = "github.secret"
```

- IdP には、戻り先の URL として `{public_url}/v1/auth/callback/{name}` を登録する
- `open_registration = true` は、社内の人しかログインできない IdP にだけ使う。Google や GitHub では、だれでも登録できてしまう
- IdP でアカウントを止めても、ログイン中の端末は切れない。`sign-out` で切る（またログインできる人は入り直せる）
- 使っている人のいる IdP を設定から消すと、それでしか入れない人の数を起動のときに警告する
- パスキーに設定は要らない。**`public_url` のホスト名を変えると、登録済みのパスキーはすべて使えなくなる。**
  ホスト名が IP アドレスのサーバでは使えない（手元で試すときは `http://localhost:8080` にする）

### 中身の方式を変える

サーバを動かしたまま行う。仕組みは [`server-content-modes.md`](design/data/server-content-modes.md)。

1. 設定ファイルの `content` を変え、`content apply` を実行する（サーバを起動し直してもよい）
2. `content status` で進み具合を見る。各置き場の所有者の端末が 1 度同期するまで進まない。`readable` へは所有者の同意も要る。
   ブラウザだけを使っている人の置き場は、その人がアプリを使い始めるまで進まない（別の理由として数える）
3. `ready` と出たら `content switch`。待てない置き場を残すときは `--leave-unfinished`（残りは後で自動で切り替わる）
4. 7 日たったら `content finalize` で古い方式の本体を消す

| 用途 | コマンド |
| --- | --- |
| 設定ファイルの方式を目標にする | `content apply` |
| 様子を見る | `content status`（`--json` で機械の読める形） |
| 切り替える | `content switch`（`--leave-unfinished`） |
| 変換を止める・続ける | `content pause` / `content resume` |
| 古い本体と、止まった予定表の配信の設定を消す | `content finalize` |

やめるときは `content` を元に戻して `content apply`。

### 前段に中継を置く

公開するときは TLS を受け持つ中継を前に置く。更新の通知（`/v1/sync/events`）は、応答をためずに流す必要がある。
サーバが付ける `X-Accel-Buffering: no` で nginx はためなくなる。

nginx（`server` の中）:

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_set_header Connection "";
    proxy_read_timeout 60s;        # サーバは 25 秒ごとに空のコメントを送る
    client_max_body_size 64m;      # 荷を送る要求の上限
}
```

Caddy:

```caddyfile
sync.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

- Caddy は `text/event-stream` をためない。圧縮（`encode`）を使うときも、この種類は対象に加えない
- 予定表の URL（`/calendar/{トークン}.ics`）は、それだけで中身を読める秘密。サーバはログに出さないが、中継の記録には残る。
  nginx では `/calendar/` を別の `location` に分けて `access_log off;` を付ける。Caddy は `log` を書かなければ残さない
- 1 台の端末がつながりを 1 本使い続ける。nginx の `worker_connections` は、端末の数の 2 倍より多くする

### アプリからつなぐ

1. `serve` で起動し、`invite` で招待コードを作る
2. アプリの 設定 > データ同期 >「同期サーバ」に `http://127.0.0.1:8080` を入れてログインし、ブラウザでアカウントを作る
   （`http` を使えるのは同じ端末のサーバだけ。ほかは `https`）
3. 載せるプロジェクトを選ぶ

サーバを挟んだ 2 台の同期と 3 人の共有のテストは `cargo test -p flequit-sync-tests`。同じテストを両方の方式で走らせる。

### テスト（PostgreSQL）

`cargo test` では `flequit-server` のテストのうち PostgreSQL の分が「ignored」になる。両方を走らせるには:

```bash
./scripts/test-server-postgres.sh
```

- `FLEQUIT_TEST_POSTGRES_URL`（例: `postgres://postgres:password@localhost/postgres`）があればそのサーバを使う。
  テストごとにデータベースを作って消すので、データベースを作れるユーザーを渡す
- 無ければ、インストール済みの PostgreSQL から一時のサーバを起動し、終わったら消す（Linux / macOS）

### テスト（ブラウザ）

サーバのログイン画面とアカウントのページを、本物のブラウザ（Chromium の仮想の認証器つき）と一時の IdP で確かめる。
Node.js の Playwright と Chromium が要る。CI では `build.yml` の Web のジョブが、下の Web 版の分と一緒に走らせる。

```bash
cargo build -p flequit-server
node scripts/test-server-browser.cjs
```

後ろにフォルダを付けると、画面の画像をそこに残す。

ブラウザの画面のログインと承認は、次で確かめる。先に [Web ビルド](#web-ビルド) を済ませ、8080 番を空けておく。

```bash
cargo build -p flequit-sync-tests --example web_preview
node scripts/test-web-browser.cjs
```

## モバイルビルド

手順の詳細は `mobile/android/README.md` と `mobile/ios/README.md`。

### Android

Gradle が Java（`FlequitActivity` と予約通知）のコンパイルと APK パッケージングを担い、
`preBuild` から `cargo-ndk` が `libflequit_app.so` を生成する。

| 用途 | コマンド |
| --- | --- |
| ターゲット追加 | `rustup target add aarch64-linux-android x86_64-linux-android` |
| ツール導入 | `cargo install cargo-ndk` |
| クロスコンパイル確認 | `cargo check --target aarch64-linux-android -p flequit-app --features android` |
| APK 生成 | `cd mobile/android && ./gradlew assembleDebug` |
| 予約通知とフォルダの読み書き（Java）のテスト | `cd mobile/android && ./gradlew testDebugUnitTest` |
| インストール | `cd mobile/android && ./gradlew installDebug` |
| ログ確認 | `adb logcat -s flequit` |
| 手元のサーバにつなぐ | `adb reverse tcp:8080 tcp:8080` の後、アプリで `http://127.0.0.1:8080` を入れる |
| ログインから戻る動きだけを試す | `adb shell am start -a android.intent.action.VIEW -d "com.varubogu.flequit:/callback?code=x"`（読み飛ばされ、ログに出る） |

> `--features android` は Android ターゲット指定と併用でしか通らない。
> `slint::android` 自体が `target_os = "android"` で閉じているため。

### iOS

macOS + Xcode が必要。Xcode の pre-build スクリプトが `cargo build` を呼ぶので、
通常は Xcode からのビルドだけでよい。

| 用途 | コマンド |
| --- | --- |
| ターゲット追加 | `rustup target add aarch64-apple-ios aarch64-apple-ios-sim` |
| ツール導入 | `brew install xcodegen` |
| クロスコンパイル確認 | `cargo check --target aarch64-apple-ios -p flequit-app --features ios` |
| Xcode プロジェクト生成 | `cd mobile/ios && xcodegen generate` |

## Web ビルド

`crates/client/flequit-web` はアプリの画面をブラウザで動かし、データは同期サーバに置く。
詳細は `web/README.md`。

| 用途 | コマンド |
| --- | --- |
| ターゲット追加 | `rustup target add wasm32-unknown-unknown` |
| ツール導入 | `cargo install wasm-bindgen-cli` |
| wasm ビルド | `cargo build --release -p flequit-web --target wasm32-unknown-unknown --features wasm` |
| JS グルー生成 | `wasm-bindgen --target web --no-typescript --out-dir web/pkg target/wasm32-unknown-unknown/release/flequit_web.wasm` |
| 日本語フォント作成 | `pip install fonttools && ./scripts/build-web-font.py`（npm が要る） |
| 使い捨てのサーバと一緒に配信 | `cargo run -p flequit-sync-tests --example web_preview`（`http://localhost:8080/app/`） |
| ツール無しでの検証 | `cargo test -j 4 -p flequit-web`（ホスト向けにビルドされる） |

## 依存関係の監査

| 用途 | コマンド |
| --- | --- |
| ツール導入 | `cargo install cargo-audit --locked` |
| 監査 | `cargo audit` |

脆弱性があれば失敗し、メンテナンス終了（unmaintained）は警告のまま通す。
除外は `.cargo/audit.toml` に理由つきで書く。CI は `.github/workflows/audit.yml`
が push / PR と毎週月曜に実行する。

## 配布パッケージ（デスクトップ）

| 用途 | コマンド |
| --- | --- |
| ツール導入 | `cargo install cargo-packager --locked` |
| パッケージ生成 | `cargo packager --release` |

## 修正後の確認フロー

[`rules/workflow.md`](./rules/workflow.md) が正本。
