# Automerge-Repo データフロー設計書

タスク管理アプリのデータ管理システム概念設計。UI → ViewModel → Facade → Service → Repository の階層呼び出し構造で、クリーンアーキテクチャと Automerge-Repo による CRDT 操作を提供する。

> 実装の正本は `crates/...` を参照。

## 1. アーキテクチャ

```text
Slint UI (.slint)
    ↓ callback
ViewModel → Facade → Service → Repository
                                    ├── local_automerge/
                                    ├── local_sqlite/
                                    └── cloud_automerge/
```

IPC が存在しないため、Tauri 版にあった Commands 層とシリアライズ境界は削除されている。

### レイヤー責務

| 層 | 責務 |
| --- | --- |
| ViewModel | UI 状態の保持、入力検証、楽観的更新、Facade 呼び出し |
| Facade | アプリ統合ポイント、複数サービスの協調、トランザクション境界、コマンドモデル変換 |
| Service | ドメインビジネスロジック、整合性、権限・バリデーション、ストレージ非依存 |
| Repository | データアクセスの具象実装 (CRUD・型変換・シリアライゼーション)、ストレージごとに別実装 |

詳細は `rust-guidelines.md` のクレート分割を参照。

## 2. データ階層構造

### Automerge ドキュメント分割

| ドキュメント | 内容 | 同期する相手 |
| --- | --- | --- |
| `settings.automerge` | アプリ設定 + プロジェクト一覧 + ローカル設定 + ビュー設定 | しない |
| `account.automerge` | ① マシンユーザーアカウントと、登録した②の一覧 | しない |
| `profile_{user_id}.automerge` | ② 1 人分の公開プロフィール（後で鍵の一覧も入れる） | その②とプロジェクトを共有する相手 |
| `preferences_{user_id}.automerge` | ② 1 人分の個人設定（タグのピン留め等） | その②の端末どうしだけ |
| `project_{project_id}.automerge` | プロジェクト固有データ (タスクリスト・タスク・サブタスク・タグ・メンバー) | プロジェクトのメンバー |

以前は全員のプロフィールと個人設定を `user.automerge` 1 つに入れていた。共有するものとしないものを
文書の単位で分けるため②ごとの 2 つに分け、起動時に移し替えて `user.automerge` は `.deleted/` へ移す
（`crates/infrastructure/flequit-infrastructure-automerge/src/infrastructure/users/legacy.rs`）。

### 設計根拠

- **データ一貫性**: プロジェクト内エンティティの整合性を 1 ドキュメントで保証
- **トランザクション境界**: プロジェクト内の複数変更を 1 トランザクションで処理
- **権限管理**: プロジェクト単位のアクセス制御が自然
- **パフォーマンス**: 2 層アーキテクチャにより大きなドキュメントの実行時影響を軽減
- **セキュリティ**: アカウント認証情報とユーザー情報を分離。共有するプロフィールと自分だけの個人設定も文書を分け、
  同期先へは文書の単位で渡すものを選ぶ
- **設定分離**: グローバル設定とプロジェクト固有データを独立管理

## 3. Repository API パターン

Repository 層は階層的データアクセスを提供する。詳細な API シグネチャは `crates/client/flequit-repository/src/repositories/...` を参照。

主要操作:

- **Settings document**: `list_projects()`, `get_local_settings()`, `set_local_settings()`
- **Account/User document**: `get_account()`, `set_account()`, `get_user()`, `set_user()`
- **Project document**: タスクリスト・タスク・サブタスク・タグ・メンバーの `set_x()` / `get_x(id)` / `list_x(project_id)` 系メソッド

### CRDT 操作の種類

- **Insert**: 新規エンティティ追加
- **Update**: 既存データ部分更新
- **Delete**: ドキュメントを `.deleted/` フォルダへ移動 (詳細は §6)

## 4. データフロー

```text
Slint UI → ViewModel → Facade → Service → Repository
                                              ↓
                        実装による分岐 (local_automerge / local_sqlite / cloud_automerge)
                                              ↓
                                  選択ストレージで操作
                                              ↓
                                Network Sync (必要に応じて)
```

### 2 層ストレージ (SQLite + Automerge)

- **SQLite**: 最新データの高速アクセス、インデックス・クエリ最適化
- **Automerge**: 履歴管理・同期機能に特化
- **読み込み**: SQLite から最新データを取得 (高速)
- **書き込み**: SQLite へのエンティティの書き込みと Automerge 同期キューへの登録を
  1 トランザクションで確定する。Automerge へはワーカーがバックグラウンドで反映する
  （結果整合。詳細は [`automerge-sync-queue.md`](./automerge-sync-queue.md)）
- **同期**: Automerge の変更を SQLite に反映
- **履歴**: Automerge から過去データへアクセス

```text
Repository（統合リポジトリ）
    ├─ SQLite: エンティティ CRUD ┐ 同一トランザクション
    └─ SQLite: 同期キュー INSERT ┘
                    │ コミット後に通知
                    ▼
        ワーカー → Automerge ドキュメントへ適用 → processed
```

## 5. ファイルストレージと DocumentId マッピング

### ファイル命名規則

ストレージルートは `flequit-platform::paths::data_dir()` が返すディレクトリ配下の
`automerge/` とする。パスをハードコードしてはならない。

| プラットフォーム | 実際の配置例 |
| --- | --- |
| Linux | `~/.local/share/flequit/automerge/` |
| Windows | `%LOCALAPPDATA%\varubogu\flequit\data\automerge\` |
| macOS | `~/Library/Application Support/com.varubogu.flequit/automerge/` |
| Android | アプリ内部ストレージ (`getFilesDir()`) 配下 `data/automerge/` |
| iOS | アプリコンテナの `Library/Application Support/Flequit/data/automerge/` |

配下には説明的な名前で保存する:

- `settings.automerge`
- `account.automerge`
- `profile_{user_id}.automerge`、`preferences_{user_id}.automerge` (② 1 人につき 1 つずつ)
- `project_{uuid}.automerge` (1 プロジェクト = 1 ファイル)
- `project_{uuid}.sigs/` (変更の署名の記録。同期する文書ごと。形式は [`change-signatures.md`](./change-signatures.md))

### 動的マッピング (永続化なし)

起動時にインメモリの双方向マッピング `HashMap<DocumentId, Filename>` を構築。永続化されたマッピングファイルは使用しない。

1. **起動時スキャン**: `FileStorage::new()` がストレージディレクトリ内の全 `.automerge` ファイルをスキャン (`.deleted/` 除外)
2. **DocumentId 抽出**: ファイル内容から DocumentId を抽出
3. **DocumentId 生成**: 抽出失敗時はファイル名から UUID v5 で決定的に生成
4. **マッピング構築**: 双方向マップをメモリ内に構築
5. **実行時アクセス**: 全ファイル操作でインメモリマッピングを使用

実装参照: `crates/infrastructure/flequit-infrastructure-automerge/src/infrastructure/file_storage.rs`

### ファイルポータビリティの利点

- **共有容易**: ユーザーが `.automerge` ファイルを直接コピーしてデータ共有可能
- **クラウドストレージ互換**: シンボリックリンクで動作
- **ゼロコンフィグレーション**: コピーされたファイルが即座に動作
- **クリーンなストレージ**: メタデータファイル不要

## 6. ドキュメント削除とゴミ箱機能

物理削除ではなく **`.deleted/` フォルダへの移動** で削除を実現する。誤削除からの保護、データバックアップ、監査証跡の利点を得る。

### ファイル構造

```text
<data_dir>/automerge/
├── settings.automerge          # 有効
├── project_xxx.automerge       # 有効
└── .deleted/                   # 削除済み
    ├── project_yyy.automerge
    ├── project_yyy.meta.json   # 削除メタデータ
    └── ...
```

### 削除メタデータ (`.meta.json`)

- `doc_type`: ドキュメントタイプ + ID
- `deleted_at`: 削除日時 (ISO 8601 / UTC)
- `original_filename`: 元のファイル名
- `original_path`: 元のファイルパス

### 削除処理フロー

1. メモリキャッシュから削除 (`DocumentManager::delete()`)
2. 元ファイルの存在確認
3. `.deleted/` フォルダ作成 (なければ)
4. ファイルを `.deleted/` に移動
5. メタデータ `.meta.json` 作成
6. ログ記録

### `FileStorage` 初期化時の除外

起動時スキャンで `.deleted/` フォルダ内・ディレクトリ・`.meta.json` を除外する。

### 将来的な拡張

- **復元機能**: メタデータから元のパスを取得し、ファイルを元の場所に戻す
- **完全削除**: デスクトップは `trash` クレートで OS ゴミ箱へ、モバイルは完全削除
- **自動クリーンアップ**: 指定日数経過後の削除ファイルを自動処理

### 設計の利点

- 二段階の安全網: アプリ内復元 → OS ゴミ箱 → 完全削除
- クロスプラットフォーム統一動作
- フォルダごとコピーでバックアップ完了
- 実装シンプル (ファイル移動のみ)
- 段階的な拡張が可能

## 7. エラーハンドリング

### エラー変換フロー

```text
RepositoryError → ServiceError → （ViewModel で i18n コードへ変換）→ UI
```

| 層 | エラー | 役割 |
| --- | --- | --- |
| Repository | `RepositoryError` | データアクセスエラー (ストレージ固有) |
| Service | `ServiceError` | ドメインロジックエラー (`#[from] RepositoryError` で自動変換) |
| Facade | `ServiceError` | 複数サービス協調時も同一型で返す（層専用型を増やさない） |
| ViewModel | `UiError` | 表示直前に i18n コードへマップする |

Tauri 版にあった `CommandError`（IPC 用の文字列化エラー）は不要になった。
エラーは型のまま ViewModel まで到達する。

### データ整合性エラー

- **削除済みエンティティへの操作**: `.deleted/` 配下のドキュメントへの操作は `RepositoryError` で失敗
- **バリデーションエラー**: 必須フィールド不足・型制約違反等。入力値検証は Service、データ制約は Repository

### Automerge への反映エラー

- 書き込み操作そのものは SQLite のコミットで成功する。Automerge への反映の失敗は
  ワーカーが再試行し、UI にはエラーを返さない（[`automerge-sync-queue.md`](./automerge-sync-queue.md) §5）

### 同期エラー

- **リトライ**: 周期的同期 → 次回同期で再実行 / 手動同期 → ユーザー再実行
- **オフライン対応**: ローカル動作が基本、同期はオプション。ネットワーク切断時も通常動作継続

## 8. 主要機能

- **CRDT 操作**: 自動マージ、競合解決の自動化、履歴管理
- **同期**: ローカルファースト (SQLite ベース)、増分同期、競合検知の自動解決、Web バックエンド or クラウドストレージへの同期
- **データ管理**: 型安全な構造体操作、階層的データアクセス、トランザクション管理
- **型安全性**: Rust 厳格型システム + 必須フィールド (id / created_at / updated_at) + その他は Optional (拡張性考慮)
