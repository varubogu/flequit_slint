# Web API 設計書

Flequit の同期サーバ（認証、②の結び付け、端末の承認、置き場と荷の送受信、共有、読めない方式の鍵の受け渡し、方式の変更まで実装済み。更新の通知、予定表の配信、ブラウザのための読み書きも実装済み）の API の一覧。同期の仕組みは [`../data/server-sync.md`](../data/server-sync.md)。

## 1. 基本設計

| 項目 | 内容 |
| --- | --- |
| 形式 | RESTful API |
| 通信 | JSON。荷の本体は base64url の文字列にする |
| プロトコル | HTTPS |
| 認証 | Bearer (JWT)。取得方法は [`../data/authentication.md`](../data/authentication.md) |
| ベース URL | サーバごと（セルフホストするため決まった URL は無い） |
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
アプリはパスワードを送らない。方式の理由は [`../data/authentication.md`](../data/authentication.md)、
外部の IdP・パスキー・アカウントのページは [`../data/external-login.md`](../data/external-login.md) を参照。

| エンドポイント | 説明 | 主リクエスト | 主レスポンス |
| --- | --- | --- | --- |
| `GET /v1/auth/methods` | 使えるログイン方法 | - | `password`（bool）, `passkey`（bool）, `providers[]`（設定した IdP の名前） |
| `GET /v1/auth/authorize` | ログイン画面（ブラウザで開く） | `redirect_uri`, `state`, `code_challenge`, `code_challenge_method=S256`, `device_id`（サーバとのつながりごとの ID）, `device_name` | `redirect_uri?code=…&state=…` へリダイレクト。モバイルの戻り先（`com.varubogu.flequit:/callback`）へは、そこへ戻るボタンのある画面 |
| `GET /v1/auth/register` | アカウントを作る画面（ログイン画面から移る） | `authorize` と同じ | 同上 |
| `GET /v1/auth/reset-password` | パスワードの再設定の画面（管理者が URL を出す） | `token` | - |
| `POST /v1/auth/external/{IdP の名前}` | IdP でのログインを始める（ログイン画面のボタン） | `authorize` と同じ値、または `destination=account` | IdP へリダイレクト |
| `GET /v1/auth/callback/{IdP の名前}` | IdP から戻る所 | `state`, `code` | `authorize` の戻り先かアカウントのページへリダイレクト。アカウントが無ければ、作るかを確かめる画面 |
| `POST /v1/auth/external-register` | 確かめる画面から、アカウントを作る | `newcomer`（画面が持つ値）, `invite` | `authorize` の戻り先へリダイレクト |
| `POST /v1/auth/passkey/options`、`POST /v1/auth/passkey`、`GET /v1/auth/passkey.js` | パスキーでのログイン（ログイン画面が使う） | - | `authorize` の戻り先かアカウントのページへリダイレクト |
| `GET /account` | アカウントのページ（ブラウザで開く。ログインし直しを求める） | - | ログイン方法の追加と削除、メールアドレスの変更、アカウントの削除の画面。預けている量も出す。操作は `POST /account/…` |
| `POST /v1/auth/token` | トークンの発行・更新 | `grant_type`（`authorization_code` / `refresh_token`）, `code` + `code_verifier` または `refresh_token` | `access_token`, `refresh_token`, `expires_in`, `user_id`（②を結び付けるまでは null） |
| `POST /v1/auth/revoke` | サインアウト | `refresh_token` | - |
| `GET /v1/auth/sessions` | ログイン中の端末とブラウザの一覧 | - | `sessions[{ id, device_id, device_name, is_browser, last_used_at, is_current }]` |
| `DELETE /v1/auth/sessions/{id}` | 端末かブラウザのサインアウト。承認を待つブラウザを断るのも同じ | - | - |

ブラウザの画面は `/v1/auth/token` と `/v1/auth/revoke` の代わりに、クッキーを使う経路（「ブラウザのログイン」）を使う。

### 予定表の配信

| エンドポイント | 説明 | 主リクエスト | 主レスポンス |
| --- | --- | --- | --- |
| `GET /v1/calendar-feeds` | 配信の一覧 | - | `feeds[{ id, name, query, timezone, created_at, last_fetched_at, problem }]` |
| `PUT /v1/calendar-feeds/{id}` | 名前と条件の変更 | `name`, `query`, `timezone` | - |
| `POST /v1/calendar-feeds` | 配信 URL の発行 | `name`, `query`, `timezone` | `id`, `url`（トークン入り。この応答でだけ返す） |
| `POST /v1/calendar-feeds/{id}/rotate` | トークンの再発行 | - | `url` |
| `DELETE /v1/calendar-feeds/{id}` | 配信の失効 | - | - |
| `GET /calendar/{token}.ics` | 配信（認証ヘッダー無し） | - | iCalendar |

- `problem` は `condition`・`not_ready`・`no_projects`・`sealed`・`incomplete` のどれか。問題が無ければ付けない。意味と
  配信の応答は [`../data/calendar-delivery.md`](../data/calendar-delivery.md) を参照
- `created_at` と `last_fetched_at` は UNIX 時刻のミリ秒

## 3. 同期 API

送受信の単位（荷）、置き場、アクセスの一覧、判定の決まりは [`../data/server-sync.md`](../data/server-sync.md) を参照。
同期の本体はバイナリの荷を含むため、`items` の送受信だけは JSON ではなく CBOR（`application/cbor`）にする。

| エンドポイント | 説明 | 主リクエスト | 主レスポンス |
| --- | --- | --- | --- |
| `GET /v1/server` | サーバの情報（ログイン不要） | - | 対応する同期の形式の版, 新しい置き場の方式, 登録の受け付け |
| `POST /v1/users/challenge` | ②を結び付けるための一度きりの値 | - | `nonce` |
| `POST /v1/users/link` | ②と端末鍵を結び付ける | `user_id`, `root`, `public_key`, `nonce`, `sig`, `keys`（鍵の一覧の項目） | 次の行と同じ |
| `GET /v1/users/me` | 自分の結び付き | - | `user_id`, `root`, `is_approved`（この端末が承認済みか）, `email`（ログインの名前。アドレスの無い人は IdP での名前かパスキーの名前） |
| `GET /v1/users/{user_id}/{root}/keys` | ②の鍵の一覧（共有相手・参加の依頼の相手だけ） | - | `keys` |
| `POST /v1/users/{user_id}/{root}/keys` | ほかの人の鍵の項目を届ける（登録していないメンバーの荷を所有者が載せるため） | `keys` | `added`（増えた数） |
| `GET /v1/users/me/keys` | 自分の②の鍵の一覧 | - | `keys` |
| `POST /v1/users/me/keys` | 鍵の追加・失効の項目を足す。承認した端末の依頼は消える | `keys` | `added`（増えた数） |
| `GET` `POST /v1/device-requests` | 端末の承認の依頼。公開鍵と端末名は、結び付けとログインのときのものを使う | `receive_key`（端末の受け取り鍵の項目） | `requests[{ id, public_key, receive_key, device_name, created_at }]` |
| `DELETE /v1/device-requests/{id}` | 依頼を断る、取り下げる | - | - |
| `POST /v1/spaces` | 置き場を作る | `doc`, `kind`, `mode`（端末が求める方式。サーバの方式と違えば `SYNC_005`） | `space_id` |
| `DELETE /v1/spaces/{id}` | 置き場を消す（所有者だけ） | - | - |
| `POST /v1/sync/status` | 読める置き場の様子をまとめて聞く | - | `store_id`, `content`（新しい置き場の方式）, `target`（変えようとしている先の方式）, `spaces[{ space_id, doc, kind, mode, role, last_seq, access_seq, record_seqs, member_requests, are_keys_due, change }]`（`member_requests` は参加の依頼の数。所有者にだけ知らせる。`are_keys_due` は、鍵を包み直すか足す必要があるか。`change` は方式の変更のために端末にしてほしいこと。`prepare`: 所有者の準備 / `confirm`: 写しを開けることの確認 / `renew_key`: やめた変更でサーバの知った鍵の更新） |
| `GET /v1/spaces/{id}/items?after={番号}` | 荷を受け取る | - | `items[{ seq, record, mode, epoch, body }]`, `has_more` |
| `POST /v1/spaces/{id}/items` | 荷を送る | `items`（全体で 64 MiB まで） | `results[]`（`stored`: 通し番号 / `rejected`: 理由。鍵の世代が古ければ `old_key`、方式が違えば `wrong_mode`、所有者の保存量の上限を超えれば `over_limit`） |
| `GET /v1/spaces/{id}/access?from={連番}` | アクセスの一覧の履歴 | - | `lists` |
| `POST /v1/spaces/{id}/access` | 新しい一覧 | `list`, `keys`（鍵の世代が変わるときだけ。`previous`: 1 つ前の世代の鍵、`wraps[{ recipient, wrap }]`） | - |
| `POST /v1/spaces/{id}/leave` | 退出 | `items`（退出の変更までの自分の荷） | - |
| `GET /v1/spaces/{id}/member-requests` | 参加の依頼（所有者は全員分、ほかの人は自分の分だけ） | - | `requests[{ user_id, root, display_name, created_at }]` |
| `POST /v1/spaces/{id}/member-requests` | 参加を頼む | `display_name` | - |
| `DELETE /v1/spaces/{id}/member-requests/{user_id}/{root}` | 依頼を断る（所有者）、取り下げる（本人） | - | - |
| `GET /v1/spaces/{id}/key-wraps` | 今の世代の鍵の包みと、前の世代の鍵 | - | `epoch`, `previous[{ epoch, sealed }]`, `wraps[{ recipient, wrap }]`（全員あて。開けられるのは宛先の端末だけ） |
| `POST /v1/spaces/{id}/key-wraps` | 今の世代の鍵の包みを足す | `epoch`, `wraps`（所有者は全員分、ほかの人は自分の端末あてだけ） | - |
| `GET /v1/spaces/{id}/mode-change` | 進んでいる方式の変更の様子 | - | `target`, `server_key`（サーバの受け取り鍵）, `next_epoch`, `prepared`（預かった準備と、確かめるための写しの荷。`list`, `keys`, `sample`） |
| `POST /v1/spaces/{id}/mode-change` | 方式の変更のための所有者の準備と、写しを開けたことの報告 | `step`: `prepare`（`list`: 新しい一覧, `keys`: 切り替えた後の鍵, `key`: サーバあての変換用の鍵） / `confirm`（署名付きの報告） | - |

- 荷を送る要求は、一部だけ受け付けることがある。拒んだ荷より後の、同じ鍵の荷も拒む（連番が続かないため）
- 読めない置き場と存在しない置き場は区別せず、どちらも 404 を返す
- 承認されていない端末が使えるのは、認証、②の結び付け、自分の鍵の一覧、端末の承認の依頼だけ

### 更新の通知

`GET /v1/sync/events`（Server-Sent Events）。イベントは `changed` だけで、中身は無い。
詳しくは [`../data/server-events.md`](../data/server-events.md)。

### ブラウザのための読み書き

設定 `web` のあるサーバだけにある（無ければ `404`）。`sealed` のサーバでは `SYNC_005`。承認済みの端末かブラウザが使える
（`POST /v1/web/key` は端末だけ）。型は `flequit-web-api`、仕組みは
[`../data/web-app.md`](../data/web-app.md)「読み書き」。

| エンドポイント | 説明 | 主リクエスト | 主レスポンス |
| --- | --- | --- | --- |
| `POST /v1/web/key` | サーバが代わりに署名する鍵。無いか失効していれば作る | - | `public_key`, `is_approved`（鍵の一覧で認められているか） |
| `GET /v1/web/access` | Web で使うことの様子 | - | `key`（上の応答と同じ。まだ作っていなければ `null`）, `is_web_only`（使えるが、端末鍵が無い） |
| `GET /v1/web/browsers` | 承認を待っているブラウザ | - | `browsers[{ id, name, confirmation_code, created_at }]` |
| `POST /v1/web/browsers/{id}/approve` | ブラウザの承認。鍵を委ねていなければ `AUTH_006` | `confirmation_code`（見比べた値） | `{}` |
| `GET /v1/web/documents` | 読める文書の一覧 | - | `documents[{ document: { kind, id }, version, space_id }]`（`space_id` は招待コードに入れる置き場。自分が所有するプロジェクトだけ）, `is_preparing`（組み立てている途中の文書がある。聞き直す）, `has_unreadable`, `is_unsettled`（`settle` を頼む） |
| `GET /v1/web/projects/{id}` | プロジェクトの中身。ゴミ箱のものも含む | - | `version`, `contents` |
| `GET /v1/web/profiles/{user_id}` | 自分か、共有相手のプロフィール。鍵の一覧は除く | - | 同上 |
| `GET /v1/web/preferences` | 自分の個人設定（タグのピン留めと、参加を頼んだプロジェクト `asked[{ project_id, is_waiting }]`） | - | 同上 |
| `POST /v1/web/writes` | 1 回の操作での変更。全部入るか、全部入らない | `id`（操作ごとの一度きりの ID）, `writes[{ base, kind, … }]`（`base` は元にした版。16 MiB まで） | `versions[]`（書いた後の版。`writes` と同じ順） |
| `GET /v1/web/requests` | 自分が所有するプロジェクトへの参加の依頼。承認は `writes` の `put_member` | - | `requests[{ project_id, user_id, root, display_name }]` |
| `DELETE /v1/web/projects/{id}/requests/{user_id}/{root}` | 参加の依頼を断る | - | `{}` |
| `POST /v1/web/joins` | 招待コードで参加を頼む。招待コードの所有者の置き場でなければ 404 | `space_id`, `project_id`, `owner_id`, `owner_root`, `display_name` | `{}` |
| `DELETE /v1/web/joins/{project_id}` | 参加の依頼を取り下げる。頼んでいなければ何もしない | - | `{}` |
| `POST /v1/web/projects/{id}/leave` | プロジェクトから退出する。所有者はできない | - | `{}` |
| `POST /v1/web/settle` | 承認や退出の後始末（参加済みの記録、プロフィールを見せる相手、履歴の引き受け） | - | `{}` |

- `kind` は `project`（`project_id`, `edits[{ op, value }]`）・`profile`（`user`）・`preferences`（`edits`）のどれか。同じ文書は
  1 つの要求に 1 度だけ
- 版は中を見ずに、同じかどうかだけを比べる。`versions` は `base` にその変更だけを足した時点で、ほかの人が書いた分は
  入っていない。続けて書くときの `base` に使い、一覧の版と違えば取り直す
- 組み立てが 10 秒で終わらなければ `GENERAL_006`（`Retry-After: 5`）。一覧だけは `is_preparing` を付けて返す

### ブラウザのログイン

画面（`web/login.js`）だけが使う。仕組みは [`../data/web-app.md`](../data/web-app.md)「ログインと承認」。
クッキーを使う経路（表の「クッキー」）は、`Origin` が自分のサーバでなければ `GENERAL_004`。

| エンドポイント | 認証 | 説明 | 主リクエスト | 主レスポンス |
| --- | --- | --- | --- | --- |
| `GET /app/…` | - | 画面のファイル | - | - |
| `GET /v1/web/login` | - | ログイン画面へ送る。`/app/?code=…` に戻る | - | - |
| `POST /v1/web/session` | クッキー | 認可コードをログインに換える | `code` | `access_token`, `expires_in`, `version`（配っている画面の版）と、次の行 |
| `GET /v1/web/session` | トークン | ログインの様子。承認を待つ間に見る | - | `session_id`, `user_id`, `root`（②がまだ無ければ `null`）, `can_start`（②が無く、アプリを使わずに始められる）, `email`, `is_approved`, `is_delegated`（鍵を委ねてある）, `confirmation_code`（承認されるまで） |
| `POST /v1/web/session/renew` | クッキー | 新しいアクセストークン | - | `POST /v1/web/session` と同じ |
| `POST /v1/web/session/end` | クッキー | サインアウト | - | `{}` |
| `POST /v1/web/recovery/challenge` | トークン | 復旧鍵で署名する一度きりの値 | - | `nonce`, `key`（一緒に委ねる鍵の公開鍵。委ねてあれば `null`） |
| `POST /v1/web/recovery` | トークン | 復旧鍵での承認 | `nonce`, `signature`, `entry`（鍵を委ねる、鍵の一覧の項目） | `GET /v1/web/session` と同じ |
| `POST /v1/web/start/challenge` | トークン | アプリを使わずに始めるための一度きりの値。始められないログインは `GENERAL_004` | - | `nonce`, `key`（委ねる鍵の公開鍵） |
| `POST /v1/web/start` | トークン | 始める。サーバがもう知っている②は `AUTH_005` | `nonce`, `signature`, `display_name`（100 文字まで）, `root`（復旧鍵を足す項目）, `entry`（鍵を委ねる項目） | `GET /v1/web/session` と同じ |

## 4. エラー処理

### エラーコード体系

| カテゴリ | コード | 内容 |
| --- | --- | --- |
| 認証 | `AUTH_001` | 認証情報が無効 |
| 認証 | `AUTH_002` | トークンの有効期限切れ |
| 認証 | `AUTH_003` | リフレッシュトークンの再使用を検知（セッションを失効） |
| 認証 | `AUTH_004` | 端末が承認されていない |
| 認証 | `AUTH_005` | メールアドレス・アカウント・②が、すでに別のものと結び付いている |
| 認証 | `AUTH_006` | サーバに署名を委ねていないか、委ねるのをやめた |
| 同期 | `SYNC_001` | 記録の連番が続かない（足りない荷から送り直す） |
| 同期 | `SYNC_002` | 同じ連番に違う記録がある |
| 同期 | `SYNC_003` | 署名か鍵が無効 |
| 同期 | `SYNC_004` | 書ける役割でない |
| 同期 | `SYNC_005` | 置き場の方式がサーバの方式と違う（作るとき）、または変わった（封を付け外しして送り直す） |
| 同期 | `SYNC_006` | 鍵の世代が古い（新しい鍵で封じ直す） |
| 同期 | `SYNC_007` | アクセスの一覧が古い（取り込んで作り直す） |
| 同期 | `SYNC_008` | 同期の形式の版が合わない |
| 同期 | `SYNC_009` | 置き場の所有者が保存量の上限に達している |
| 同期 | `SYNC_010` | ブラウザの見ていた版をサーバが知らない（取り直してからやり直す） |
| 一般 | `GENERAL_001` | サーバーエラー |
| 一般 | `GENERAL_002` | 無効なリクエスト |
| 一般 | `GENERAL_003` | 無いか、読む権限が無い |
| 一般 | `GENERAL_004` | その操作はできない |
| 一般 | `GENERAL_005` | 失敗が続いたので受け付けない |
| 一般 | `GENERAL_006` | 混んでいて受け付けられない（`Retry-After` の後にやり直す） |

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
