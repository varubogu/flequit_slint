# アカウント・ユーザー系エンティティ定義

アカウントは 2 段に分ける。共通フォーマットは `_template.md`、認証の流れは
[`../authentication.md`](../authentication.md) を参照。

| 段 | エンティティ | 単位 | 見える範囲 | 持つもの |
| --- | --- | --- | --- | --- |
| ① マシンユーザーアカウント | `Account` | 端末 × OS ユーザー | 端末の中だけ。同期しない | 登録した②の一覧（`AccountUser`）。タスクは持たない |
| ② 公開用ユーザーアカウント | `User` | 人（同期先ごと） | 共有相手に見える | プロフィール。メンバー・担当者になる |

①は複数の②を登録でき、同じ②は別の端末の①にも登録できる。初回起動で①と②を 1 つずつ作り、登録する。

> 移行中: `Account` は①と②が 1 対 1 だった頃の項目（`user_id`・`email`・`display_name`・`avatar_url`・
> `provider`・`provider_id`）をまだ持つ。起動時にこれらを 1 件の登録（`users`）へ移し、古い版のアプリが
> 読めるよう既定の②と同じ値を書き続ける。移行が行き渡ったら外す（`plans/plan.md` 5.5）。

## Account — accounts

**役割**: ① マシンユーザーアカウント。端末 × OS ユーザーごとに自動で 1 つ作る。認証は OS のユーザーログインに任せる。
`AccountId` は端末の外へ出さない（[`../data-security.md`](../data-security.md#1-id-設計とセキュリティ)）。

### フィールド

| 論理名 | 物理名 | Rust 型 | 制約 | デフォルト | 外部キー | 説明 |
| --- | --- | --- | --- | --- | --- | --- |
| アカウント ID | id | AccountId | PK, NN | - | - | 内部識別子（非公開） |
| アクティブ状態 | is_active | bool | NN | true | - | - |
| 作成日時 | created_at | DateTime\<Utc\> | NN | - | - | - |
| 最終更新日時 | updated_at | DateTime\<Utc\> | NN | - | - | - |
| 登録した② | users | Vec\<AccountUser\> | NN | `[]` | - | 下の `AccountUser` の一覧。SQLite では JSON の配列 |

### 制約・インデックス

- PRIMARY KEY: `id`
- NOT NULL: `id, is_active, created_at, updated_at, users`
- インデックス: `created_at`

### 関連

- users（`users` の各要素の `user_id` が指す②）

### 補足

端末の外へは同期しない。OS 認証によるアプリロックは①にかける。

---

## AccountUser（`accounts.users` の要素）

**役割**: ①に②を登録した記録。②をどの方法で認証するかと、同期先へ名乗るときの端末 ID を持つ。
①も登録も端末の外へ同期せず件数も少ないため、別のテーブルにせず①の中に一覧として持つ。

### フィールド

| 論理名 | 物理名 | Rust 型 | 制約 | デフォルト | 外部キー | 説明 |
| --- | --- | --- | --- | --- | --- | --- |
| ユーザー ID | user_id | UserId | NN | - | users.id | ② |
| 認証方法 | auth_method | String | NN | - | - | `local` / `cloud_storage` / `server` |
| ログイン方法 | provider | Option\<String\> | - | NULL | - | サーバでのログイン方法（`password` / `google` / `github` / `apple`）。表示用 |
| 接続先 | location | Option\<String\> | - | NULL | - | サーバの URL、または同期フォルダの場所 |
| メール | email | Option\<String\> | - | NULL | - | 表示用 |
| 端末 ID | device_id | DeviceId | UK, NN | - | - | 同期先へ名乗る端末の ID。登録ごとに別の乱数 |
| 表示順序 | order_index | i32 | NN | 0 | - | 画面で②を並べる順 |
| サーバ | servers | Vec\<ServerLink\> | NN | `[]` | - | 登録しているサーバ。要素は URL（`url`）、サーバごとの端末 ID（`device_id`）、ログイン方法（`provider`）、表示用のメール（`email`）、作成日時（`created_at`） |
| 作成日時 | created_at | DateTime\<Utc\> | NN | - | - | - |
| 最終更新日時 | updated_at | DateTime\<Utc\> | NN | - | - | - |

### 制約・インデックス

- 1 つの①の中で `user_id` と `device_id` は重ならない（アプリで守る）
- NOT NULL: `user_id, auth_method, device_id, order_index, created_at, updated_at`

### 関連

- accounts（持ち主の①）, users（②）

### 補足

- 端末の外へは同期しない。サーバのトークンはここではなく OS の資格情報ストアに、`device_id` をキーにして置く
- `device_id` を登録ごとに分けるのは、別々の同期先（仕事用と個人用のサーバ等）が同じ端末だと突き合わせられないようにするため
- 同じ②を同期フォルダと複数のサーバで併用するため、サーバとのつながりは `servers` に持つ。アプリからの登録（段階 3）は
  未実装で、まだ書き込まれない。`auth_method = "server"` は使わない
  （[`server-sync.md`](../server-sync.md)「②の登録と端末」）
- 外部 IdP 側の ID（Google の `sub` 等）はサーバだけが持ち、端末には置かない

---

## User — users

**役割**: ② 公開用ユーザーアカウント。`UserId` は他者から参照可能で、プロジェクトメンバーやタスク担当者として使用される。サーバに登録しても ID は変わらない。

### フィールド

| 論理名 | 物理名 | Rust 型 | 制約 | デフォルト | 外部キー | 説明 |
| --- | --- | --- | --- | --- | --- | --- |
| ユーザー ID | id | UserId | PK, NN | - | - | 公開識別子 |
| ユーザー名 | username | String | UK, NN | - | - | - |
| 表示名 | display_name | Option\<String\> | - | NULL | - | - |
| メール | email | Option\<String\> | - | NULL | - | - |
| アバター URL | avatar_url | Option\<String\> | - | NULL | - | - |
| 自己紹介 | bio | Option\<String\> | - | NULL | - | - |
| タイムゾーン | timezone | Option\<String\> | - | NULL | - | - |
| アクティブ状態 | is_active | bool | NN | true | - | - |
| 作成日時 | created_at | DateTime\<Utc\> | NN | - | - | - |
| 最終更新日時 | updated_at | DateTime\<Utc\> | NN | - | - | - |

### 制約・インデックス

- PRIMARY KEY: `id` / UNIQUE: `username`
- NOT NULL: `id, username, is_active, created_at, updated_at`
- インデックス: `username` (UNIQUE), `created_at`

### 関連

- accounts（`users` で登録している端末の①）, members (プロジェクト参加), task_assignments（サブタスクを含む）
