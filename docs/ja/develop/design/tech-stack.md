# 技術スタック・プロジェクト構造

## 対応プラットフォーム

Flequit (Slint 版) は **Rust 単一プロセス** のネイティブアプリケーションである。
WebView / IPC を持たず、UI からドメインロジックまでを 1 つのバイナリで完結させる。

| プラットフォーム | 対応 | 実装フェーズ | ビルド手段 |
| --- | --- | --- | --- |
| Windows | 必須 | Phase 1 | `cargo build` + `cargo-packager` |
| macOS | 必須 | Phase 1 | `cargo build` + `cargo-packager` |
| Linux | 必須 | Phase 1 | `cargo build` + `cargo-packager` |
| Android | 必須 | Phase 2 | Gradle + `cargo-ndk`（`mobile/android/`） |
| iOS | 必須 | Phase 2 | XcodeGen + `cargo build --target aarch64-apple-ios`（`mobile/ios/`） |
| Web (WASM) | サーバ必須 | Phase 2 | `wasm-bindgen`（`crates/client/flequit-web` + `web/`） |

- **Phase 1 / Phase 2** は実装着手順であり、設計・ドキュメントは最初から全対応で記述する。
- Web は、アプリと同じ `flequit-ui` と `flequit-core` をブラウザで動かし、保存だけを同期サーバへの要求に差し替える
  （[`data/web-app.md`](data/web-app.md)）。ブラウザの中には何も保存しない。
- Slint の iOS サポートは **Rust のみ**。本プロジェクトは Rust 単一言語のため制約にならない。
- UI は単一コードベースとし、画面幅のブレークポイントでレイアウトを切り替える
  （`design/ui/responsive-layout.md` 参照）。

## 技術スタック

### UI

- **フレームワーク**: Slint 1.x（`.slint` 宣言的 UI 言語 + Rust バインディング）
- **レンダラ**: FemtoVG（デスクトップ既定）/ Skia（モバイル・高負荷描画時の選択肢）
- **ウィンドウ/バックエンド**: winit（デスクトップ）/ `android-activity`（Android）/ UIKit（iOS）
- **i18n**: Slint 組み込み翻訳（`@tr()` + bundled translations）
- **アイコン**: SVG アセット（`crates/client/flequit-ui/ui/assets/icons/`）
- **テーマ**: Slint global singleton によるトークン定義（ライト/ダーク/カスタム）

### コア / データ

- **言語**: Rust（edition 2024）
- **データベース**: SQLite（Sea-ORM、local-first）
  - モバイルでは `libsqlite3-sys` の `bundled` feature でクロスコンパイルする
- **CRDT**: Automerge（pure Rust のため全プラットフォームで同一コード）
  - 開発ビルドでも `automerge` と `hexane` は最適化し、debug assertions を切る
    （ルートの `Cargo.toml` の `[profile.dev.package.*]`）。最適化なしでは内部検証が
    操作ごとにドキュメント全体を走査し、タスク 17 件の保存に約 60 秒かかった
- **非同期ランタイム**: Tokio
- **ロギング**: `tracing` + `tracing-subscriber`
  - Android は `tracing-android`、iOS は OSLog へ出力先を切り替える

### プラットフォーム連携

OS 連携 API はプラットフォームごとに可否と実装が異なるため、
**`flequit-platform` クレートで抽象化する**。UI やコアから OS API を直接呼ばない。

| 機能 | デスクトップ実装 | Android | iOS |
| --- | --- | --- | --- |
| データ/設定ディレクトリ解決 | `directories` | `android-activity` の内部ストレージパス | `NSDocumentDirectory` |
| ファイル選択 | `rfd` | SAF（Storage Access Framework）経由 | UIDocumentPicker 経由 |
| 通知 | `notify-rust` | 通知チャネル API | `UNUserNotificationCenter` |
| システムトレイ | `tray-icon` | 非対応（機能自体を無効化） | 非対応（同左） |
| URL を既定アプリで開く | `opener` | Intent | `UIApplication.open` |
| タイムゾーンの名前 | `iana-time-zone` | `iana-time-zone` | `iana-time-zone` |
| 削除ファイルの退避 | `trash`（OS ゴミ箱） | アプリ内 `.deleted/` のみ | アプリ内 `.deleted/` のみ |

未対応機能は `Capability` として実行時に問い合わせ、UI 側で該当項目を非表示にする。
詳細は `design/platform/platform-abstraction.md` を参照。

### ツールチェーン

- **パッケージマネージャ**: Cargo のみ（Node.js / Bun への依存なし）
- **型チェック**: `cargo check --quiet`
- **Lint**: `cargo clippy`
- **Format**: `cargo fmt --all`
- **テスト**: `cargo test -j 4`
- **デスクトップ配布パッケージ**: `cargo-packager`
- **Android ビルド**: `xbuild`
- **iOS ビルド**: XcodeGen + Xcode

## Rust クレート構成

`crates/` 配下の workspace クレート。どのフォルダ（`shared` / `client` / `infrastructure` / `server` / `testing`）に
置くかは、誰が使うかで決める（[`../rules/file-structure.md`](../rules/file-structure.md)）:

| クレート | 責務 |
| --- | --- |
| `flequit-platform` | プラットフォーム抽象化（パス解決・通知・ダイアログ・裏の処理と待ち時間・Capability 判定） |
| `flequit-model` | ドメインモデル構造体、ID 型・enum |
| `flequit-query` | 検索の構文と評価、繰り返しの展開、タスクの木、`.ics` の生成。アプリと同期サーバの共通部分で、純粋な計算だけを置く |
| `flequit-repository` | Repository トレイト（契約）と `RepositoryError` |
| `flequit-core` | ドメインロジック（facade / service） |
| `flequit-infrastructure-sqlite` | SQLite 永続化実装 |
| `flequit-automerge` | Automerge の文書の形、読み書き、変更の署名と検証。アプリと同期サーバの共通部分で、文書のファイルには触れない |
| `flequit-infrastructure-automerge` | Automerge 永続化実装（開いている文書の管理、ファイルへの保存、Repository） |
| `flequit-infrastructure-remote` | 同期サーバの HTTP クライアント（ureq + rustls）とブラウザでのログイン |
| `flequit-infrastructure` | 複数インフラを合成する統合 Facade |
| `flequit-settings` | 設定ファイルの読み書き |
| `flequit-sync` | アプリと同期サーバの共通部分（荷、アクセスの一覧、封）。封は RustCrypto の `aes-gcm` と `hpke` |
| `flequit-server` | 同期サーバの実行ファイル。HTTP は axum。SQLite、または feature `postgres` で PostgreSQL に保存する。方式を変える前の空き容量は `fs4` で調べ、更新の通知のストリームは `futures-util` で作る。配る画面は `flate2` で縮めておく。外部の IdP への通信は ureq + rustls、パスキーの署名の確認は `ring` |
| `flequit-infrastructure-web` | ブラウザの保存（メモリと、同期サーバへの要求） |
| `flequit-web-api` | ブラウザと同期サーバの間の型（読み書きの要求と応答） |
| `flequit-sync-tests` | サーバを挟んだ 2 台の同期と 3 人の共有のテスト（テストだけのクレート） |
| `flequit-testing` | テスト用ヘルパ |
| `flequit-ui` | Slint UI 定義 + ViewModel 層 |
| `flequit-web` | ブラウザの入口（wasm32）。`flequit-ui` と `flequit-infrastructure-web` をつなぐ |
| `flequit-app` | 実行バイナリ（初期化・DI・イベントループ・各プラットフォームのエントリポイント） |

依存方向ルール:

```text
flequit-platform ──────────────────────────┐
flequit-model → flequit-query              │
       → flequit-repository                │
         → flequit-core                    │
           → flequit-infrastructure-*  ←────┤
             → flequit-infrastructure       │
           → flequit-ui ←───────────────────┘
             → flequit-app（flequit-infrastructure にも依存）
```

- `flequit-platform` はほかのクレートに依存しない葉クレート。
  `flequit-infrastructure-*`（パス解決）と `flequit-ui`（ダイアログ・通知・裏の処理）から参照される。
- `flequit-ui`・`flequit-core`・`flequit-repository` はブラウザ向けにも組み立てるので、データベースと Tokio の
  ランタイムに依存しない（[`data/web-app.md`](./data/web-app.md)）。
- `flequit-automerge` は `flequit-model` にだけ依存する。
- `flequit-sync` は `flequit-automerge`（署名）に、`flequit-server` は `flequit-sync` に依存する。
  `flequit-infrastructure-remote` も `flequit-sync` と `flequit-web-api` に依存する。
  どれも UI・core・アプリ用の SQLite には依存せず、アプリは `flequit-server` に依存しない。
- `flequit-query` は `flequit-model` にだけ依存し、Slint・Tokio・データベースを使わない。
- `flequit-web-api` は `flequit-model` にだけ依存する。`flequit-server`・`flequit-infrastructure-web`・
  `flequit-infrastructure-remote` が使う。
- `flequit-infrastructure-web` は `flequit-core` と `flequit-web-api` の上に置き、データベース・Automerge・ほかの
  `flequit-infrastructure*` に依存しない。core・UI・アプリはこれに依存しない。
- `crates/shared/` のクレートは `shared/` の中だけに、`flequit-server` も `shared/` にだけ依存する。
- 逆方向の依存は禁止。`cargo tree` と CI の依存チェック（`scripts/check-crate-deps.sh`）で検証する。

## プロジェクト構造

ディレクトリツリーの正本は
[`../rules/file-structure.md`](../rules/file-structure.md)。
配置ルールと禁止事項もそちらにまとめてある。

## Svelte + Tauri 版からの主な変更点

| 項目 | Svelte + Tauri 版 | Slint 版 |
| --- | --- | --- |
| UI 記述 | `.svelte` + Tailwind | `.slint` + テーマ global |
| プロセス構成 | WebView + Rust の 2 プロセス | Rust 単一プロセス |
| UI ↔ ロジック | Tauri IPC（JSON シリアライズ） | 直接関数呼び出し |
| 状態管理 | Svelte runes ストア | Slint Property / Model + ViewModel |
| レスポンシブ | Tailwind のブレークポイント | Slint の `states` + 幅条件プロパティ |
| i18n | Inlang Paraglide | Slint bundled translations |
| 型共有 | Specta による Rust → TS 生成 | 共有不要（同一言語） |
| OS 連携 | Tauri プラグイン | `flequit-platform` クレート |
| モバイル | Tauri 2 モバイル（WebView） | Slint ネイティブ（Android / iOS） |
| ビルド | Bun + Vite + Tauri CLI | Cargo + xbuild + Xcode |
