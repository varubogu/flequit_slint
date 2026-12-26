//! 表を作る。SQLite と PostgreSQL で同じ定義を使う

use sea_orm_migration::prelude::*;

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
