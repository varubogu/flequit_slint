//! 表を作る。SQLite と PostgreSQL で同じ定義を使う

use sea_orm_migration::prelude::*;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    // dyn justified: `MigratorTrait` の戻り値の型で決まっている
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(InitialSchema)]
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
