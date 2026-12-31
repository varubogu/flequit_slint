# ファイル構成・プロジェクト構造

ディレクトリツリーの **正本は本書**。他のドキュメントは本書へリンクする
（`design/tech-stack.md` はクレートの責務一覧のみを持つ）。

```text
(root)
├── Cargo.toml                       # workspace 定義
├── rust-toolchain.toml
├── crates/
│   ├── shared/                     # アプリと同期サーバの両方が使う
│   │   ├── flequit-model/               # ドメインモデル構造体、ID 型・enum
│   │   ├── flequit-query/               # 検索・繰り返し・予定表の純粋な計算（アプリと同期サーバの共通部分）
│   │   ├── flequit-automerge/           # Automerge の文書の形、読み書き、変更の署名と検証
│   │   │   └── src/
│   │   │       ├── project/             # プロジェクトの文書（集合、まとめて読む）
│   │   │       ├── profile.rs, preferences.rs
│   │   │       ├── collection/          # エンティティの集合を置く形
│   │   │       ├── json/                # Automerge と JSON の相互変換
│   │   │       ├── draft.rs, mirror.rs  # 変更を 1 つ書く、SQLite の内容に合わせる
│   │   │       └── signatures/          # 鍵、記録、検証
│   │   ├── flequit-sync/                # アプリと同期サーバの共通部分（荷、アクセスの一覧、封）
│   │   └── flequit-web-api/             # ブラウザと同期サーバの間の型
│   ├── client/                     # アプリとブラウザの画面
│   │   ├── flequit-platform/            # プラットフォーム抽象化
│   │   │   └── src/
│   │   │       ├── capability.rs        # 実行時 Capability 判定
│   │   │       ├── paths.rs             # データ/設定/キャッシュ/ログ ディレクトリ
│   │   │       ├── notification.rs      # ローカル通知
│   │   │       ├── file_dialog.rs       # ファイル選択
│   │   │       ├── opener.rs            # 外部アプリ起動
│   │   │       ├── lifecycle.rs         # サスペンド/レジューム
│   │   │       ├── error.rs
│   │   │       └── platform/            # desktop / android / ios（cfg はここだけ）
│   │   ├── flequit-settings/            # 設定ファイルの読み書き
│   │   │   └── tests/
│   │   ├── flequit-repository/          # Repository トレイト（契約）
│   │   │   ├── src/repositories/
│   │   │   └── tests/
│   │   ├── flequit-core/                # ドメインロジック
│   │   │   └── src/
│   │   │       ├── facades/             # トランザクション境界・複数 service の協調
│   │   │       ├── services/            # ドメインロジック（ストレージ非依存）
│   │   │       └── errors/
│   │   ├── flequit-ui/                  # Slint UI + ViewModel
│   │   │   ├── build.rs                 # slint-build（コンパイル + 翻訳バンドル）
│   │   │   ├── ui/                      # .slint ファイル群
│   │   │   │   ├── main.slint           # ルートウィンドウ
│   │   │   │   ├── globals/             # theme / layout / app-state / capabilities /
│   │   │   │   │                        #   actions / i18n / settings / types
│   │   │   │   ├── components/          # 再利用コンポーネント
│   │   │   │   ├── views/               # 画面単位
│   │   │   │   │   ├── sidebar/
│   │   │   │   │   ├── task-list/
│   │   │   │   │   ├── task-detail/
│   │   │   │   │   ├── tags/
│   │   │   │   │   └── settings/
│   │   │   │   └── assets/              # アイコン・フォント
│   │   │   ├── src/
│   │   │   │   ├── lib.rs
│   │   │   │   ├── bindings.rs          # slint::include_modules! の再エクスポート
│   │   │   │   ├── error.rs             # UiError
│   │   │   │   ├── adapters/            # ドメイン型 ↔ Slint 型（純粋関数）
│   │   │   │   └── viewmodels/          # UI 状態とコールバック実装
│   │   │   │       ├── app.rs           # 全体の初期化・配線
│   │   │   │       ├── task_list_ui.rs  # 展開状態などのビュー状態
│   │   │   │       ├── reload_gate.rs
│   │   │   │       ├── ordering/ recurrence/ search/ settings/
│   │   │   │       └── project_editor.rs, tag_editor.rs
│   │   │   └── tests/
│   │   │       └── interaction.rs       # 操作の結合テスト（UI シェル）
│   │   ├── flequit-app/                 # 実行バイナリ
│   │   │   └── src/
│   │   │       ├── main.rs              # デスクトップのエントリポイント
│   │   │       ├── lib.rs               # 共通ブートストラップ・init_logging
│   │   │       ├── entry_android.rs     # android_main（feature = "android"）
│   │   │       └── entry_ios.rs         # iOS エントリ（feature = "ios"）
│   │   └── flequit-web/                 # ブラウザの入口（wasm32）
│   │       └── src/
│   │           ├── browser.rs           # JavaScript から呼ぶ関数（feature `wasm`）
│   │           └── page.rs              # 画面と、サーバとのつながりの表示
│   ├── infrastructure/             # アプリとブラウザの、保存と通信の実装
│   │   ├── flequit-infrastructure/      # 複数インフラを合成する統合 Facade
│   │   │   └── src/
│   │   │       ├── unified/             # エンティティごとの Repository（SQLite と Automerge を合わせる）
│   │   │       ├── automerge_sync/      # SQLite の変更を Automerge へ反映するキュー
│   │   │       ├── folder_sync/         # 同期フォルダによる同期（port.rs が core の口の実装）
│   │   │       ├── server_sync/         # 同期サーバとの同期
│   │   │       └── infrastructure_repositories/ # Facade 本体、まとめて書く処理、署名、診断
│   │   ├── flequit-infrastructure-automerge/
│   │   │   ├── src/
│   │   │   │   ├── document.rs, document_manager.rs, file_storage.rs # 開いている文書と .deleted/ の管理
│   │   │   │   ├── signing.rs, verified_import.rs # 手元の変更への署名、届いた変更の取り込み
│   │   │   │   └── repositories/
│   │   │   └── tests/
│   │   ├── flequit-infrastructure-sqlite/
│   │   │   ├── src/
│   │   │   │   ├── models/              # Sea-ORM エンティティ
│   │   │   │   ├── migrator/
│   │   │   │   ├── repositories/
│   │   │   │   ├── database_manager.rs
│   │   │   │   ├── core_ports_impls.rs
│   │   │   │   └── bin/                 # migration_runner
│   │   │   └── tests/
│   │   ├── flequit-infrastructure-remote/ # 同期サーバの HTTP クライアントとブラウザでのログイン
│   │   └── flequit-infrastructure-web/  # ブラウザの保存（メモリと同期サーバへの要求）
│   ├── server/                     # 同期サーバ
│   │   └── flequit-server/              # 同期サーバ
│   │       ├── src/store/               # 保存と読み書きの判定（SQLite / PostgreSQL）
│   │       ├── src/http/                # API、ログインとアカウントの画面
│   │       └── tests/{store,http,content}/  # 両方のデータベースで走る同じテスト
│   └── testing/                    # テスト用
│       ├── flequit-testing/             # テスト用ヘルパ（データビルダー）
│       └── flequit-sync-tests/          # サーバを挟んだ 2 台の同期と 3 人の共有のテスト
├── i18n/                            # 翻訳ファイル
│   ├── flequit-ui.pot
│   ├── en/LC_MESSAGES/flequit-ui.po
│   └── ja/LC_MESSAGES/flequit-ui.po
├── mobile/
│   ├── android/                     # Gradle + cargo-ndk
│   └── ios/                         # XcodeGen 設定・Info.plist
├── web/                             # wasm の配信ディレクトリ（index.html + pkg/）
├── deploy/
│   └── server/                     # 同期サーバのコンテナ（イメージ、Compose、Caddy、設定の見本）
├── scripts/
│   ├── check-crate-deps.sh          # 依存方向・cfg 隔離・依存ツリーが 1 つであることの検証
│   ├── test-server-postgres.sh      # 同期サーバのテスト（PostgreSQL 込み）
│   ├── test-server-browser.cjs      # 同期サーバのログインを本物のブラウザで確かめる
│   ├── test-server-container.sh     # 同期サーバのイメージを起動して確かめる
│   ├── test-prepare.sh              # テスト用 SQLite DB / ディレクトリ準備
│   └── sync-agent-skills.sh         # エージェント設定の同期
├── plans/                           # 移植計画・設計判断の記録
└── docs/                            # プロジェクトドキュメント
```

**統合テストはルート直下ではなく、各クレートの `tests/` に置く**
（ルートに `tests/` は存在しない）。

## 配置ルール

クレートを置くフォルダは、誰が使うかで決める。

| フォルダ | 置くもの |
| --- | --- |
| `crates/shared/` | アプリと同期サーバの両方が使う |
| `crates/client/` | アプリとブラウザの画面だけが使う |
| `crates/infrastructure/` | アプリとブラウザの、保存と通信の実装 |
| `crates/server/` | 同期サーバだけが使う |
| `crates/testing/` | テストだけが使う |

| 内容 | 配置先 |
| --- | --- |
| 画面全体 | `crates/client/flequit-ui/ui/views/<screen>/` |
| 複数画面で使う UI 部品 | `crates/client/flequit-ui/ui/components/` |
| アプリ全体で共有する状態・トークン | `crates/client/flequit-ui/ui/globals/` |
| ドメイン型 → UI 型の変換 | `crates/client/flequit-ui/src/adapters/` |
| UI 状態とコールバック実装 | `crates/client/flequit-ui/src/viewmodels/` |
| 画面 1 操作に対応する API | `crates/client/flequit-core/src/facades/` |
| ドメインロジック | `crates/client/flequit-core/src/services/` |
| OS 依存処理 | `crates/client/flequit-platform/src/platform/` |
| クレート内の単体テスト | 同一ソース内の `#[cfg(test)] mod tests` |
| クレート内の結合テスト | `crates/<group>/<crate>/tests/` |
| UI 操作の結合テスト | `crates/client/flequit-ui/tests/interaction.rs` |

## 禁止事項

- `crates/client/flequit-ui/ui/` にドメインロジックを置く
- `crates/client/flequit-ui` 以外に `.slint` を置く
- `flequit-platform` 以外に `#[cfg(target_os = ...)]` を書く
- `crates/client/flequit-ui/src/adapters/` に I/O を持ち込む
