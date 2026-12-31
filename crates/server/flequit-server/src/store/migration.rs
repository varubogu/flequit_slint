//! 表を作る。SQLite と PostgreSQL で同じ定義を使う

use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{DbBackend, TransactionTrait};

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    // dyn justified: `MigratorTrait` の戻り値の型で決まっている
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(InitialSchema),
            Box::new(LoginSchema),
            Box::new(SharingSchema),
            Box::new(SealedSchema),
            Box::new(ContentChangeSchema),
            Box::new(CalendarSchema),
            Box::new(LoginMethodSchema),
            Box::new(WebSchema),
            Box::new(BrowserSchema),
            Box::new(UsageSchema),
        ]
    }
}

struct InitialSchema;

impl MigrationName for InitialSchema {
    fn name(&self) -> &str {
        "m20261225_000001_initial_schema"
    }
}

fn uuid(name: &'static str) -> ColumnDef {
    ColumnDef::new(name).uuid().not_null().take()
}

fn blob(name: &'static str) -> ColumnDef {
    ColumnDef::new(name).blob().not_null().take()
}

fn text(name: &'static str) -> ColumnDef {
    ColumnDef::new(name).text().not_null().take()
}

fn integer(name: &'static str) -> ColumnDef {
    ColumnDef::new(name).big_integer().not_null().take()
}

/// 置き場を消すと一緒に消える
fn of_space(table: &'static str) -> ForeignKeyCreateStatement {
    ForeignKey::create()
        .from(table, "space_id")
        .to("spaces", "id")
        .on_delete(ForeignKeyAction::Cascade)
        .take()
}

fn tables() -> Vec<TableCreateStatement> {
    vec![
        // データベースの識別子と、保存時の鍵が合っているかを確かめる見本。1 行だけ
        Table::create()
            .table("store_meta")
            .col(ColumnDef::new("id").integer().not_null().primary_key())
            .col(uuid("store_id"))
            .col(blob("key_check"))
            .take(),
        // 鍵の一覧を預かっている人（`UserId` と指紋の起点の組）
        Table::create()
            .table("principals")
            .col(uuid("user_id"))
            .col(blob("root"))
            .col(integer("created_at"))
            .primary_key(Index::create().col("user_id").col("root"))
            .take(),
        // 鍵の一覧の項目（署名付きの JSON）を、届いた順に
        Table::create()
            .table("key_entries")
            .col(uuid("user_id"))
            .col(blob("root"))
            .col(integer("position"))
            .col(text("entry"))
            .primary_key(Index::create().col("user_id").col("root").col("position"))
            .foreign_key(
                ForeignKey::create()
                    .from("key_entries", ("user_id", "root"))
                    .to("principals", ("user_id", "root"))
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .take(),
        // 鍵からその持ち主を引く。同じ公開鍵を複数の人が一覧に入れることがある
        Table::create()
            .table("principal_keys")
            .col(blob("key_id"))
            .col(uuid("user_id"))
            .col(blob("root"))
            .primary_key(Index::create().col("key_id").col("user_id").col("root"))
            .foreign_key(
                ForeignKey::create()
                    .from("principal_keys", ("user_id", "root"))
                    .to("principals", ("user_id", "root"))
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .take(),
        Table::create()
            .table("spaces")
            .col(uuid("id").primary_key().take())
            .col(blob("doc"))
            .col(text("kind"))
            // 今の方式。変換はこの値を置き場ごとに切り替える
            .col(text("mode"))
            .col(uuid("creator_user_id"))
            .col(blob("creator_root"))
            // 最後の荷の通し番号。荷が無ければ 0
            .col(integer("last_seq"))
            // 最後のアクセスの一覧の連番。まだ無ければ NULL
            .col(ColumnDef::new("access_seq").big_integer())
            .col(integer("created_at"))
            .take(),
        // アクセスの一覧（署名付きの JSON）の履歴
        Table::create()
            .table("access_lists")
            .col(uuid("space_id"))
            .col(integer("seq"))
            .col(text("list"))
            .primary_key(Index::create().col("space_id").col("seq"))
            .foreign_key(&mut of_space("access_lists"))
            .take(),
        // 最新のアクセスの一覧を引きやすく展開したもの。所有者も 1 行になる
        Table::create()
            .table("space_members")
            .col(uuid("space_id"))
            .col(uuid("user_id"))
            .col(blob("root"))
            .col(text("role"))
            // 退出した。所有者が一覧から外すまで行を残す
            .col(ColumnDef::new("has_left").boolean().not_null())
            .primary_key(Index::create().col("space_id").col("user_id").col("root"))
            .foreign_key(&mut of_space("space_members"))
            .take(),
        // 荷の、方式によらない部分。書き換えない
        Table::create()
            .table("items")
            .col(uuid("space_id"))
            .col(integer("seq"))
            .col(blob("key_id"))
            .col(integer("record_seq"))
            .col(text("record"))
            .col(integer("created_at"))
            .primary_key(Index::create().col("space_id").col("seq"))
            .foreign_key(&mut of_space("items"))
            .take(),
        // 荷の本体。方式の変換の間は、同じ荷に新旧 2 行ができる
        Table::create()
            .table("item_bodies")
            .col(uuid("space_id"))
            .col(integer("seq"))
            .col(text("mode"))
            .col(ColumnDef::new("epoch").big_integer())
            .col(blob("body"))
            .primary_key(Index::create().col("space_id").col("seq").col("mode"))
            .foreign_key(
                ForeignKey::create()
                    .from("item_bodies", ("space_id", "seq"))
                    .to("items", ("space_id", "seq"))
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .take(),
    ]
}

fn indexes() -> Vec<IndexCreateStatement> {
    vec![
        Index::create()
            .name("items_by_record")
            .table("items")
            .col("space_id")
            .col("key_id")
            .col("record_seq")
            .unique()
            .take(),
        Index::create()
            .name("space_members_by_person")
            .table("space_members")
            .col("user_id")
            .col("root")
            .take(),
        Index::create()
            .name("spaces_by_creator")
            .table("spaces")
            .col("creator_user_id")
            .col("creator_root")
            .col("doc")
            .take(),
    ]
}

#[async_trait::async_trait]
impl MigrationTrait for InitialSchema {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in tables() {
            manager.create_table(table).await?;
        }
        for index in indexes() {
            manager.create_index(index).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in [
            "item_bodies",
            "items",
            "space_members",
            "access_lists",
            "spaces",
            "principal_keys",
            "key_entries",
            "principals",
            "store_meta",
        ] {
            manager
                .drop_table(Table::drop().table(table).take())
                .await?;
        }
        Ok(())
    }
}

/// ログイン、端末のセッション、端末の承認の依頼
struct LoginSchema;

impl MigrationName for LoginSchema {
    fn name(&self) -> &str {
        "m20261225_000002_login"
    }
}

/// セッションを消すと一緒に消える
fn of_session(table: &'static str) -> ForeignKeyCreateStatement {
    ForeignKey::create()
        .from(table, "session_id")
        .to("sessions", "id")
        .on_delete(ForeignKeyAction::Cascade)
        .take()
}

fn login_tables() -> Vec<TableCreateStatement> {
    vec![
        // ログイン手段と、結び付けた②（1 つまで）
        Table::create()
            .table("login_accounts")
            .col(uuid("id").primary_key().take())
            // 前後の空白を除いて小文字にしたもの
            .col(text("email").unique_key().take())
            .col(text("password_hash"))
            .col(ColumnDef::new("user_id").uuid())
            .col(ColumnDef::new("root").blob())
            .col(integer("created_at"))
            .take(),
        // 続けて失敗した回数。登録の無いメールアドレスにも作るので、アドレスはハッシュにする
        Table::create()
            .table("login_attempts")
            .col(blob("email_hash").primary_key().take())
            .col(integer("failures"))
            .col(integer("blocked_until"))
            .take(),
        // 1 度だけ使える値（招待、パスワードの再設定、認可コード、②の結び付け）。値はハッシュだけを持つ
        Table::create()
            .table("one_time_tokens")
            .col(blob("hash").primary_key().take())
            .col(text("purpose"))
            .col(text("payload"))
            .col(integer("expires_at"))
            .take(),
        // ログイン中の端末。端末鍵は②を結び付けたときに入る
        Table::create()
            .table("sessions")
            .col(uuid("id").primary_key().take())
            .col(uuid("account_id"))
            .col(uuid("device_id"))
            .col(text("device_name"))
            .col(ColumnDef::new("device_key").blob())
            .col(integer("created_at"))
            .col(integer("last_used_at"))
            .col(integer("expires_at"))
            .foreign_key(
                ForeignKey::create()
                    .from("sessions", "account_id")
                    .to("login_accounts", "id")
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .take(),
        // 交換済みのものも、再使用に気付けるよう期限まで残す
        Table::create()
            .table("refresh_tokens")
            .col(blob("hash").primary_key().take())
            .col(uuid("session_id"))
            .col(ColumnDef::new("is_used").boolean().not_null())
            .col(integer("created_at"))
            .foreign_key(&mut of_session("refresh_tokens"))
            .take(),
        Table::create()
            .table("device_requests")
            .col(uuid("session_id").primary_key().take())
            .col(integer("created_at"))
            .foreign_key(&mut of_session("device_requests"))
            .take(),
        // サーバどうしで共有する秘密。保存時の鍵で暗号化する
        Table::create()
            .table("server_secrets")
            .col(text("name").primary_key().take())
            .col(blob("value"))
            .take(),
    ]
}

fn login_indexes() -> Vec<IndexCreateStatement> {
    vec![
        Index::create()
            .name("login_accounts_by_person")
            .table("login_accounts")
            .col("user_id")
            .col("root")
            .unique()
            .take(),
        Index::create()
            .name("sessions_by_device")
            .table("sessions")
            .col("account_id")
            .col("device_id")
            .unique()
            .take(),
        Index::create()
            .name("refresh_tokens_by_session")
            .table("refresh_tokens")
            .col("session_id")
            .take(),
    ]
}

#[async_trait::async_trait]
impl MigrationTrait for LoginSchema {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in login_tables() {
            manager.create_table(table).await?;
        }
        for index in login_indexes() {
            manager.create_index(index).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in [
            "server_secrets",
            "device_requests",
            "refresh_tokens",
            "sessions",
            "one_time_tokens",
            "login_attempts",
            "login_accounts",
        ] {
            manager
                .drop_table(Table::drop().table(table).take())
                .await?;
        }
        Ok(())
    }
}

/// 共有しているプロジェクトへの、参加の依頼
struct SharingSchema;

impl MigrationName for SharingSchema {
    fn name(&self) -> &str {
        "m20261225_000003_sharing"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for SharingSchema {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table("member_requests")
                    .col(uuid("space_id"))
                    .col(uuid("user_id"))
                    .col(blob("root"))
                    .col(text("display_name"))
                    .col(integer("created_at"))
                    .primary_key(Index::create().col("space_id").col("user_id").col("root"))
                    .foreign_key(&mut of_space("member_requests"))
                    .take(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table("member_requests").take())
            .await
    }
}

/// `sealed` の置き場の鍵と、承認を待つ端末の受け取り鍵
struct SealedSchema;

impl MigrationName for SealedSchema {
    fn name(&self) -> &str {
        "m20261225_000004_sealed"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for SealedSchema {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 今の世代の鍵を、受け取り鍵ごとに包んだもの。世代が変わると入れ替わる
        manager
            .create_table(
                Table::create()
                    .table("key_wraps")
                    .col(uuid("space_id"))
                    .col(blob("recipient"))
                    .col(blob("wrap"))
                    .primary_key(Index::create().col("space_id").col("recipient"))
                    .foreign_key(&mut of_space("key_wraps"))
                    .take(),
            )
            .await?;
        // `epoch` の世代の鍵を、1 つ後の世代の鍵で封じたもの
        manager
            .create_table(
                Table::create()
                    .table("previous_keys")
                    .col(uuid("space_id"))
                    .col(integer("epoch"))
                    .col(blob("sealed"))
                    .primary_key(Index::create().col("space_id").col("epoch"))
                    .foreign_key(&mut of_space("previous_keys"))
                    .take(),
            )
            .await?;
        // 受け取り鍵の無い依頼は承認できない。端末は次のログインで頼み直す
        manager
            .exec_stmt(Query::delete().from_table("device_requests").take())
            .await?;
        manager
            .alter_table(
                Table::alter()
                    .table("device_requests")
                    .add_column(text("receive_key").default(""))
                    .take(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table("device_requests")
                    .drop_column("receive_key")
                    .take(),
            )
            .await?;
        for table in ["previous_keys", "key_wraps"] {
            manager
                .drop_table(Table::drop().table(table).take())
                .await?;
        }
        Ok(())
    }
}

/// 中身の方式の変更
struct ContentChangeSchema;

impl MigrationName for ContentChangeSchema {
    fn name(&self) -> &str {
        "m20261226_000005_content_change"
    }
}

fn flag(name: &'static str) -> ColumnDef {
    ColumnDef::new(name).boolean().not_null().take()
}

#[async_trait::async_trait]
impl MigrationTrait for ContentChangeSchema {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // サーバ全体の方式。1 行だけ
        manager
            .create_table(
                Table::create()
                    .table("content_state")
                    .col(ColumnDef::new("id").integer().not_null().primary_key())
                    // 新しく作る置き場の方式。切り替えの命令で `target` に変わる
                    .col(text("content"))
                    .col(text("target"))
                    .col(flag("is_paused"))
                    // 変換を進めているサーバと、その期限。期限が過ぎたらほかのサーバが引き継ぐ
                    .col(ColumnDef::new("worker").uuid())
                    .col(integer("worker_until"))
                    .col(ColumnDef::new("problem").text())
                    .take(),
            )
            .await?;
        // 置き場ごとの進み具合。所有者の準備が届いてからある
        manager
            .create_table(
                Table::create()
                    .table("space_changes")
                    .col(uuid("space_id").primary_key().take())
                    // 写しを作り直すたびに変わる。古い写しの続きを書かないようにする
                    .col(uuid("token"))
                    .col(text("target"))
                    .col(text("stage"))
                    // 準備をした時点の、アクセスの一覧の連番
                    .col(integer("access_seq"))
                    // 所有者が預けたもの（JSON）。変換に要る鍵はサーバの受け取り鍵で包んである
                    .col(text("preparation"))
                    // この通し番号まで写した・確かめた
                    .col(integer("copied_seq"))
                    .col(integer("verified_seq"))
                    // 検証に落ちて、写しを 1 度作り直した
                    .col(flag("has_failed"))
                    .col(ColumnDef::new("problem").text())
                    .col(ColumnDef::new("switched_at").big_integer())
                    .foreign_key(&mut of_space("space_changes"))
                    .take(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["space_changes", "content_state"] {
            manager
                .drop_table(Table::drop().table(table).take())
                .await?;
        }
        Ok(())
    }
}

/// 予定表の配信
struct CalendarSchema;

impl MigrationName for CalendarSchema {
    fn name(&self) -> &str {
        "m20261226_000006_calendar_feeds"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for CalendarSchema {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table("calendar_feeds")
                    .col(uuid("id").primary_key().take())
                    // URL の秘密のハッシュ。元の値はどこにも残さない
                    .col(blob("token_hash").unique_key().take())
                    .col(uuid("user_id"))
                    .col(blob("root"))
                    // 名前、条件、タイムゾーン（JSON）。保存時の鍵で暗号化してある
                    .col(blob("settings"))
                    .col(integer("created_at"))
                    .col(ColumnDef::new("last_fetched_at").big_integer())
                    .take(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("calendar_feeds_by_person")
                    .table("calendar_feeds")
                    .col("user_id")
                    .col("root")
                    .take(),
            )
            .await?;
        // 荷から組み立て終えた文書。消しても、荷からもう一度作れる
        manager
            .create_table(
                Table::create()
                    .table("assembled_documents")
                    .col(uuid("space_id").primary_key().take())
                    // この通し番号の荷まで取り込んである
                    .col(integer("seq"))
                    .col(blob("body"))
                    .foreign_key(&mut of_space("assembled_documents"))
                    .take(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["assembled_documents", "calendar_feeds"] {
            manager
                .drop_table(Table::drop().table(table).take())
                .await?;
        }
        Ok(())
    }
}

/// 1 つのアカウントに複数のログイン方法。パスワードの無いアカウントもある
struct LoginMethodSchema;

impl MigrationName for LoginMethodSchema {
    fn name(&self) -> &str {
        "m20261226_000007_login_methods"
    }
}

/// SQLite は列の `NOT NULL` を外せないので、表を作り直して入れ替える
///
/// 元の表を消すと、そこを指すセッションも一緒に消える（外部キーの `CASCADE`）。端末をサインアウトさせない
/// ように、先に写しておいて戻す。
async fn rebuild_accounts(db: &impl ConnectionTrait) -> Result<(), DbErr> {
    // 指される側が先
    const DEPENDENTS: [&str; 3] = ["sessions", "refresh_tokens", "device_requests"];
    const COLUMNS: &str = "id, email, password_hash, user_id, root, created_at";

    db.execute(
        Table::create()
            .table("login_accounts_new")
            .col(uuid("id").primary_key().take())
            .col(ColumnDef::new("email").text().unique_key())
            .col(ColumnDef::new("password_hash").text())
            .col(ColumnDef::new("user_id").uuid())
            .col(ColumnDef::new("root").blob())
            .col(integer("created_at")),
    )
    .await?;
    db.execute_unprepared(&format!(
        "INSERT INTO login_accounts_new ({COLUMNS}) SELECT {COLUMNS} FROM login_accounts"
    ))
    .await?;
    for table in DEPENDENTS {
        db.execute_unprepared(&format!(
            "CREATE TABLE {table}_kept AS SELECT * FROM {table}"
        ))
        .await?;
    }
    db.execute_unprepared("DROP TABLE login_accounts").await?;
    db.execute_unprepared("ALTER TABLE login_accounts_new RENAME TO login_accounts")
        .await?;
    db.execute_unprepared(
        "CREATE UNIQUE INDEX login_accounts_by_person ON login_accounts (user_id, root)",
    )
    .await?;
    for table in DEPENDENTS {
        db.execute_unprepared(&format!("INSERT INTO {table} SELECT * FROM {table}_kept"))
            .await?;
        db.execute_unprepared(&format!("DROP TABLE {table}_kept"))
            .await?;
    }
    Ok(())
}

/// アカウントを消すと一緒に消える
fn of_account(table: &'static str) -> ForeignKeyCreateStatement {
    ForeignKey::create()
        .from(table, "account_id")
        .to("login_accounts", "id")
        .on_delete(ForeignKeyAction::Cascade)
        .take()
}

#[async_trait::async_trait]
impl MigrationTrait for LoginMethodSchema {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.get_database_backend() == DbBackend::Sqlite {
            let txn = manager.get_connection().begin().await?;
            rebuild_accounts(&txn).await?;
            txn.commit().await?;
        } else {
            for column in ["email", "password_hash"] {
                manager
                    .get_connection()
                    .execute_unprepared(&format!(
                        "ALTER TABLE login_accounts ALTER COLUMN {column} DROP NOT NULL"
                    ))
                    .await?;
            }
        }
        for table in [
            // 外部の ID プロバイダの利用者
            Table::create()
                .table("login_identities")
                .col(uuid("id").primary_key().take())
                .col(uuid("account_id"))
                .col(text("issuer"))
                // 発行者の中で変わらない ID
                .col(text("subject"))
                // 画面に出す名前。見分けるのには使わない
                .col(text("label"))
                .col(integer("created_at"))
                .col(ColumnDef::new("last_used_at").big_integer())
                .foreign_key(&mut of_account("login_identities"))
                .take(),
            Table::create()
                .table("passkeys")
                .col(uuid("id").primary_key().take())
                .col(uuid("account_id"))
                .col(blob("credential_id").unique_key().take())
                // SubjectPublicKeyInfo（DER）
                .col(blob("public_key"))
                .col(integer("counter"))
                .col(text("name"))
                .col(integer("created_at"))
                .col(ColumnDef::new("last_used_at").big_integer())
                .foreign_key(&mut of_account("passkeys"))
                .take(),
        ] {
            manager.create_table(table).await?;
        }
        for index in [
            Index::create()
                .name("login_identities_by_subject")
                .table("login_identities")
                .col("issuer")
                .col("subject")
                .unique()
                .take(),
            Index::create()
                .name("login_identities_by_account")
                .table("login_identities")
                .col("account_id")
                .take(),
            Index::create()
                .name("passkeys_by_account")
                .table("passkeys")
                .col("account_id")
                .take(),
        ] {
            manager.create_index(index).await?;
        }
        Ok(())
    }

    /// `login_accounts` の列は戻さない。パスワードの無いアカウントが残っていることがあるため
    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["passkeys", "login_identities"] {
            manager
                .drop_table(Table::drop().table(table).take())
                .await?;
        }
        Ok(())
    }
}

/// ブラウザからの読み書き
struct WebSchema;

impl MigrationName for WebSchema {
    fn name(&self) -> &str {
        "m20261228_000008_web"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for WebSchema {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in [
            // 利用者に代わって変更に署名する鍵。1 人に 1 つ
            Table::create()
                .table("web_keys")
                .col(uuid("user_id"))
                .col(blob("root"))
                // 保存時の鍵で暗号化してある
                .col(blob("secret"))
                .col(integer("created_at"))
                .primary_key(Index::create().col("user_id").col("root"))
                .take(),
            // 済んだ書き込み。送り直されたときに、二重に書かず同じ答えを返す
            Table::create()
                .table("web_writes")
                .col(uuid("user_id"))
                .col(blob("root"))
                // ブラウザが操作ごとに作る ID
                .col(uuid("id"))
                // 要求のハッシュ
                .col(blob("digest"))
                // 文書ごとの、書いた変更のハッシュ（JSON）
                .col(text("changes"))
                .col(integer("created_at"))
                .primary_key(Index::create().col("user_id").col("root").col("id"))
                .take(),
        ] {
            manager.create_table(table).await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for table in ["web_writes", "web_keys"] {
            manager
                .drop_table(Table::drop().table(table).take())
                .await?;
        }
        Ok(())
    }
}

/// ブラウザでのログインと、その承認
struct BrowserSchema;

impl MigrationName for BrowserSchema {
    fn name(&self) -> &str {
        "m20261228_000009_browsers"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for BrowserSchema {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let flag = |name: &'static str| {
            ColumnDef::new(name)
                .boolean()
                .not_null()
                .default(false)
                .take()
        };
        // SQLite は、列を 1 つずつしか足せない
        for (table, column) in [
            ("sessions", flag("is_browser")),
            // 承認するときに見比べる値
            ("sessions", ColumnDef::new("browser_code").text().take()),
            (
                "sessions",
                ColumnDef::new("approved_at").big_integer().take(),
            ),
            // ログインに使ったパスキー
            ("sessions", ColumnDef::new("passkey_id").uuid().take()),
            // このパスキーで入ったブラウザを、前に承認したことがある
            ("passkeys", flag("approves_browsers")),
        ] {
            manager
                .alter_table(Table::alter().table(table).add_column(column).take())
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (table, column) in [
            ("passkeys", "approves_browsers"),
            ("sessions", "passkey_id"),
            ("sessions", "approved_at"),
            ("sessions", "browser_code"),
            ("sessions", "is_browser"),
        ] {
            manager
                .alter_table(Table::alter().table(table).drop_column(column).take())
                .await?;
        }
        Ok(())
    }
}

/// 1 人が預けている量
struct UsageSchema;

impl MigrationName for UsageSchema {
    fn name(&self) -> &str {
        "m20261230_000010_usage"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for UsageSchema {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for column in [
            // どの人の分に数えるか
            ColumnDef::new("payer_user_id").uuid().take(),
            ColumnDef::new("payer_root").blob().take(),
            // 今の方式の荷の大きさ
            integer("stored_bytes").default(0).take(),
        ] {
            manager
                .alter_table(Table::alter().table("spaces").add_column(column).take())
                .await?;
        }
        let db = manager.get_connection();
        for sql in [
            "UPDATE spaces SET payer_user_id = creator_user_id, payer_root = creator_root",
            "UPDATE spaces SET \
             payer_user_id = (SELECT m.user_id FROM space_members m \
             WHERE m.space_id = spaces.id AND m.role = 'owner'), \
             payer_root = (SELECT m.root FROM space_members m \
             WHERE m.space_id = spaces.id AND m.role = 'owner') \
             WHERE access_seq IS NOT NULL",
            "UPDATE spaces SET stored_bytes = COALESCE((\
             SELECT SUM(LENGTH(i.record) + LENGTH(b.body)) FROM items i \
             JOIN item_bodies b ON b.space_id = i.space_id AND b.seq = i.seq \
             WHERE i.space_id = spaces.id AND b.mode = spaces.mode), 0)",
        ] {
            db.execute_unprepared(sql).await?;
        }
        manager
            .create_index(
                Index::create()
                    .name("spaces_by_payer")
                    .table("spaces")
                    .col("payer_user_id")
                    .col("payer_root")
                    .take(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_index(
                Index::drop()
                    .name("spaces_by_payer")
                    .table("spaces")
                    .to_owned(),
            )
            .await?;
        for column in ["stored_bytes", "payer_root", "payer_user_id"] {
            manager
                .alter_table(Table::alter().table("spaces").drop_column(column).take())
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use sea_orm_migration::sea_orm::{ConnectOptions, Database};

    use super::*;

    /// 前からある置き場の量も数える
    #[tokio::test]
    async fn spaces_from_before_are_measured() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("server.db");
        let path = path.display().to_string().replace('\\', "/");
        let url = format!("sqlite://{path}?mode=rwc");
        let db = Database::connect(url).await.unwrap();
        Migrator::up(&db, Some(9)).await.unwrap();
        for sql in [
            // 引き継がれた置き場と、一覧がまだ無い置き場
            "INSERT INTO spaces VALUES (x'01', x'05', 'project', 'sealed', x'0a', x'0b', 2, 1, 0)",
            "INSERT INTO spaces VALUES (x'02', x'05', 'project', 'sealed', x'0a', x'0b', 0, NULL, 0)",
            "INSERT INTO space_members VALUES (x'01', x'0a', x'0b', 'editor', 0)",
            "INSERT INTO space_members VALUES (x'01', x'0c', x'0d', 'owner', 0)",
            "INSERT INTO items VALUES (x'01', 1, x'0e', 0, 'four', 0)",
            "INSERT INTO items VALUES (x'01', 2, x'0e', 1, 'five5', 0)",
            "INSERT INTO item_bodies VALUES (x'01', 1, 'sealed', 1, x'0102')",
            "INSERT INTO item_bodies VALUES (x'01', 2, 'sealed', 1, x'010203')",
            // 変換の途中の写しは数えない
            "INSERT INTO item_bodies VALUES (x'01', 1, 'readable', NULL, x'01020304')",
        ] {
            db.execute_unprepared(sql).await.unwrap();
        }
        Migrator::up(&db, None).await.unwrap();
        for expected in [
            "id = x'01' AND payer_user_id = x'0c' AND payer_root = x'0d' AND stored_bytes = 14",
            "id = x'02' AND payer_user_id = x'0a' AND payer_root = x'0b' AND stored_bytes = 0",
        ] {
            let found = db
                .execute_unprepared(&format!("UPDATE spaces SET last_seq = 9 WHERE {expected}"))
                .await
                .unwrap();
            assert_eq!(found.rows_affected(), 1, "{expected}");
        }
        Migrator::down(&db, Some(1)).await.unwrap();
        db.close().await.unwrap();
    }

    /// 表を作り直しても、ログイン中の端末は残る
    #[tokio::test]
    async fn accounts_keep_their_sessions() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("server.db");
        // Windows の区切りの \ は、接続先の URL として読めない
        let path = path.display().to_string().replace('\\', "/");
        let mut options = ConnectOptions::new(format!("sqlite://{path}"));
        options.map_sqlx_sqlite_opts(|options| options.create_if_missing(true).foreign_keys(true));
        let db = Database::connect(options).await.unwrap();
        Migrator::up(&db, Some(6)).await.unwrap();
        for sql in [
            "INSERT INTO login_accounts VALUES (x'01', 'ann@example.com', 'hash', x'02', x'03', 4)",
            "INSERT INTO sessions VALUES (x'05', x'01', x'06', 'laptop', NULL, 7, 8, 9)",
            "INSERT INTO refresh_tokens VALUES (x'0a', x'05', 0, 11)",
            "INSERT INTO device_requests VALUES (x'05', 12, 'key')",
        ] {
            db.execute_unprepared(sql).await.unwrap();
        }
        Migrator::up(&db, None).await.unwrap();

        let run = async |sql: &str| {
            db.execute_unprepared(sql)
                .await
                .map(|done| done.rows_affected())
        };
        for sql in [
            "UPDATE login_accounts SET created_at = 5 WHERE email = 'ann@example.com' AND root = x'03'",
            "UPDATE sessions SET last_used_at = 9 WHERE account_id = x'01' AND device_name = 'laptop'",
            "UPDATE refresh_tokens SET created_at = 12 WHERE session_id = x'05'",
            "UPDATE device_requests SET created_at = 13 WHERE session_id = x'05'",
        ] {
            assert_eq!(run(sql).await.unwrap(), 1, "{sql}");
        }
        // 決まりも残る
        let twin = "INSERT INTO login_accounts VALUES (x'10', NULL, NULL, x'02', x'03', 4)";
        assert!(run(twin).await.is_err());
        let session = |id: &str, account: &str| {
            format!(
                "INSERT INTO sessions \
                 (id, account_id, device_id, device_name, created_at, last_used_at, expires_at) \
                 VALUES (x'{id}', x'{account}', x'{id}', 'x', 7, 8, 9)"
            )
        };
        run(&session("12", "01")).await.unwrap();
        let lost = session("11", "99");
        assert!(run(&lost).await.is_err());
        run("DELETE FROM login_accounts").await.unwrap();
        assert_eq!(run("DELETE FROM sessions").await.unwrap(), 0);
        db.close().await.unwrap();
    }
}
