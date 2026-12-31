# デプロイメント設計書

## 1. デプロイメント環境

### 1.1 デスクトップ配布

`cargo-packager` で各 OS のインストーラを生成する。

| OS | 形式 | 署名 |
| --- | --- | --- |
| Windows | `.msi` / `.exe`（NSIS） | Authenticode |
| macOS | `.dmg` / `.app` | Developer ID + notarization |
| Linux | `.deb` / `.rpm` / AppImage | GPG（リポジトリ配布時） |

配布経路:

- GitHub Releases（一次配布）
- Microsoft Store（Windows）
- Homebrew Cask（macOS）
- Flathub（Linux）

### 1.2 モバイル配布

| ストア | 対象 | 形式 |
| --- | --- | --- |
| Google Play ストア | Android | AAB（`xbuild` で生成） |
| App Store | iOS | IPA（Xcode Archive） |

- 自動アップデートはストアの機構に委ねる
- ベータ配布は Google Play の内部テスト / TestFlight を使用する

### 1.3 Web アプリケーション

同期サーバが画面のファイルも配る（[`data/web-app.md`](data/web-app.md)「配り方と守り」）。単独では配布しない。

### 1.4 同期サーバ

コンテナのイメージで配布する。定義は `deploy/server/`、使い方は [`../commands.md`](../commands.md)「コンテナで動かす」。

| 決めたこと | 理由 |
| --- | --- |
| 画面のファイルと PostgreSQL 対応を 1 つのイメージに入れる | サーバと画面の版が必ず揃う。使うかどうかは設定ファイルで選べる |
| 土台は distroless、専用のユーザー、読み取り専用のファイルシステム | 預かる鍵とデータの周りに、使わないプログラムを置かない |
| 保存時の鍵は、データと別のボリュームに、運営者が命令で作る | データの写しに鍵が混ざらない。自動で作ると、鍵を失ったことに気づかず新しい鍵で始めてしまう |
| TLS は Caddy の別のコンテナ | サーバは TLS を持たない（[`data/server-sync.md`](data/server-sync.md)「運用」） |
| 公開先は ghcr.io（`ghcr.io/varubogu/flequit-server`） | リポジトリと同じ場所で管理でき、CI の公開に別の秘密が要らない |
| 公開は版のタグ（`v0.1.0` など）の push だけ | マージしただけで使う人に届くことが無い。テストに通ったイメージをそのまま送る |


## 2. リリース管理

### 2.1 バージョニング

セマンティックバージョニングを採用する。

**全プラットフォームでバージョンを揃える**。workspace の `Cargo.toml` を正本とし、
Android の `versionCode` / iOS の `CFBundleVersion` はビルド時に導出する。

### 2.2 リリース前チェックリスト

- 全テストの成功確認（`cargo test -j 4`）
- 全ターゲットのビルド確認（デスクトップ 3 OS + Android + iOS）
- 依存方向・cfg 隔離の検証（`./scripts/check-crate-deps.sh`）
- 翻訳の未対応エントリがないこと
- ブレークポイント境界のレイアウト確認
- パフォーマンス要件の充足
- セキュリティチェック（`cargo audit`）
- ドキュメント更新確認

## 3. アップデート戦略

### 3.1 自動アップデート

| プラットフォーム | 方式 |
| --- | --- |
| デスクトップ（GitHub Releases 経由） | アプリ内更新チェック + ダウンロード + 再起動適用 |
| デスクトップ（ストア経由） | ストアの自動アップデート |
| Android / iOS | ストアの自動アップデート |

- アプリ内更新は `Capability::SelfUpdate` で可否を判定する
  （ストア配布版では無効化する）
- ロールバック手段を用意する（旧バージョンのバイナリを保持）

### 3.2 段階的リリース

- カナリアリリース
  - ベータユーザー向け先行配布
  - フィードバック収集
  - 問題発生時の即時停止
- 段階的ロールアウト
  - ストアの段階公開機能を使用（Google Play / App Store）
  - 地域ごとの監視

## 4. データ管理

### 4.1 ローカルデータ

- ファイルベースデータストア（SQLite + Automerge）
- 保存先は `flequit-platform::paths::data_dir()` が返すディレクトリ
- 標準的なファイル形式採用
- 外部バックアップ対応（デスクトップは `.automerge` ファイルの直接コピーが可能）
- データ移行ツール提供

### 4.2 プラットフォーム間のデータ移行

- Automerge ファイルの互換性を全プラットフォームで維持する
- エクスポート / インポート機能を提供し、
  ファイル選択は `flequit-platform::file_dialog` 経由で行う
- モバイルはサンドボックス内のみのため、共有はエクスポート機能に依存する

### 4.3 同期データ

同期サーバの設定・バックアップ・復元は [`data/server-sync.md`](data/server-sync.md)「運用」、中身の方式の切り替えは
[`data/server-content-modes.md`](data/server-content-modes.md) を参照。

## 5. ログ

### 5.1 プラットフォーム別の出力先

| プラットフォーム | 出力先 |
| --- | --- |
| デスクトップ | `flequit-platform::paths::log_dir()` 配下のローテーションファイル |
| Android | logcat（`tracing-android`）+ ファイル |
| iOS | OSLog + ファイル |

## 6. 障害対応

### 6.1 アプリケーション

- オフライン動作の保証
- データ破損防止機能（WAL モード、書き込み前の検証）
- 自動リカバリー機能
- エラーレポート送信（ユーザーの同意を得た上で）

### 6.2 モバイル固有

- 予告なきプロセス破棄への耐性（終了時保存に依存しない）
- ストレージ枯渇時の縮退動作
- 低メモリ時の Automerge ドキュメント解放

## 7. セキュリティ対策

### 7.1 アプリケーションセキュリティ

- コード署名（全プラットフォーム）
- 改ざん検知
- 安全な通信（TLS）
- モバイルはアプリサンドボックス内のみにデータを配置

### 7.2 デプロイメントセキュリティ

- 署名鍵とストア API キーは GitHub Actions のシークレットで管理し、
  リポジトリに置かない
- 依存クレートの脆弱性監査（`cargo audit` を CI で実行）

## 8. CI/CD

| ジョブ | 内容 |
| --- | --- |
| `lint` | `cargo fmt --check`, `cargo clippy -D warnings` |
| `test` | `cargo test -j 4`（Linux / macOS / Windows） |
| `deps` | `./scripts/check-crate-deps.sh`, `cargo audit` |
| `i18n` | `.pot` 差分チェック、未翻訳エントリ数の集計 |
| `build-mobile` | Android / iOS のクロスコンパイル確認 |
| `web` | Web 版のビルドと、本物のブラウザでのログイン・承認の確認 |
| `container` | 同期サーバのイメージの作成と起動の確認（作り方を変えた PR、手動、版のタグ）。タグのときだけ ghcr.io へ公開 |
| `package` | タグ push 時に各 OS のインストーラを生成 |
