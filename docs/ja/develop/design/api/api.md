# Web API 設計書

Flequit の同期サーバ (将来実装) の API 設計。現状はローカル完結 (SQLite + Automerge) で動作しており、本書は将来 Web 同期を実装する際の指針。

## 1. 基本設計

| 項目 | 内容 |
| --- | --- |
| 形式 | RESTful API |
| 通信 | JSON |
| プロトコル | HTTPS |
| 認証 | Bearer (JWT)。取得方法は [`../data/authentication.md`](../data/authentication.md) |
| ベース URL | `https://api.flequit.com` |
| バージョニング | パスプレフィックス `/v1` |
| リソースパス | `/{resource}` |

### リクエストヘッダー

- `Authorization: Bearer {token}`
- `Content-Type: application/json`
- `Accept-Language: ja-JP` 等

### レスポンスフォーマット (共通)

`status` (`success` / `error`) + `data` (成功時) + `error` (`code` + `message`) の構造。

## 2. 認証 API

ログインはサーバのログイン画面をブラウザで開く OAuth 2.0 の認可コード + PKCE（RFC 8252）に一本化する。
アプリはパスワードを送らない。方式の理由は [`../data/authentication.md`](../data/authentication.md) を参照。

| エンドポイント | 説明 | 主リクエスト | 主レスポンス |
| --- | --- | --- | --- |
| `GET /v1/auth/methods` | 使えるログイン方法 | - | `password`（bool）, `providers[]`（`google` / `github` / `apple`） |
| `GET /v1/auth/authorize` | ログイン画面（ブラウザで開く） | `redirect_uri`, `state`, `code_challenge`, `code_challenge_method=S256`, `device_id`, `user_id`（新規登録時に採用してほしい ID） | `redirect_uri?code=…&state=…` へリダイレクト |
| `POST /v1/auth/token` | トークンの発行・更新 | `grant_type`（`authorization_code` / `refresh_token`）, `code` + `code_verifier` または `refresh_token` | `access_token`, `refresh_token`, `expires_in`, `user_id` |
| `POST /v1/auth/revoke` | サインアウト | `refresh_token` | - |
| `GET /v1/auth/sessions` | ログイン中の端末の一覧 | - | `sessions[{ id, device_id, device_name, last_used_at }]` |
| `DELETE /v1/auth/sessions/{id}` | 端末ごとのサインアウト | - | - |

Web ではリフレッシュトークンを `HttpOnly` のクッキーで受け渡すため、`/v1/auth/token` と
`/v1/auth/revoke` の `refresh_token` はクッキーから読む。

### 予定表の配信

| エンドポイント | 説明 | 主リクエスト | 主レスポンス |
| --- | --- | --- | --- |
| `POST /v1/calendar-feeds` | 配信 URL の発行 | 配信の範囲 | `id`, `url`（トークン入り。この応答でだけ返す） |
| `POST /v1/calendar-feeds/{id}/rotate` | トークンの再発行 | - | `url` |
| `DELETE /v1/calendar-feeds/{id}` | 配信の失効 | - | - |
| `GET /calendar/{token}.ics` | 配信（認証ヘッダー無し） | - | iCalendar |

## 3. 同期 API

| エンドポイント | 説明 | 主リクエスト | 主レスポンス |
| --- | --- | --- | --- |
| `POST /v1/sync/tasks` | タスク同期 (差分送受信) | `last_sync_timestamp`, `changes[{ id, type, timestamp, data }]` (type は create/update/delete) | `sync_timestamp`, `changes[]`, `conflicts[{ id, server_version, client_version }]` |
| `GET /v1/sync/status` | 同期状態確認 | - | `last_sync_timestamp`, `pending_changes` |

## 4. エラー処理

### エラーコード体系

| カテゴリ | コード | 内容 |
| --- | --- | --- |
| 認証 | `AUTH_001` | 認証情報が無効 |
| 認証 | `AUTH_002` | トークンの有効期限切れ |
| 認証 | `AUTH_003` | リフレッシュトークンの再使用を検知（セッションを失効） |
| 同期 | `SYNC_001` | 同期の競合 |
| 同期 | `SYNC_002` | 無効なタイムスタンプ |
| 一般 | `GENERAL_001` | サーバーエラー |
| 一般 | `GENERAL_002` | 無効なリクエスト |

### エラーレスポンス

`status: "error"` + `error: { code, message, details? }` の構造。

## 5. セキュリティ

### 認証・認可

- アクセストークン: サーバが署名した JWT。`sub` は `UserId`（`AccountId` は含めない）。有効期限 **15 分**
- リフレッシュトークン: 推測できない乱数。有効期限 **30 日**（使うたびに延長）。使うたびに交換し、
  再使用を検知したらそのセッションを失効させる

一般的な HTTP API のセキュリティ対策（レート制限、アカウントロックアウト、
IP 監視）、パフォーマンス最適化（gzip、ETag、キャッシュヘッダー）、
OpenAPI によるドキュメント生成、セマンティックバージョニングによる変更管理は、
実装時に標準的な手法をそのまま採用する。本書では扱わない。
