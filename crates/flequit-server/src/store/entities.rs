//! 表の形。列の意味は `migration.rs` を参照

macro_rules! entity {
    ($module:ident, $table:literal, { $($(#[$attr:meta])* $field:ident: $type:ty),* $(,)? }) => {
        pub mod $module {
            use sea_orm::entity::prelude::*;

            #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
            #[sea_orm(table_name = $table)]
            pub struct Model {
                $($(#[$attr])* pub $field: $type,)*
            }

            #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
            pub enum Relation {}

            impl ActiveModelBehavior for ActiveModel {}
        }
    };
}

entity!(meta, "store_meta", {
    #[sea_orm(primary_key, auto_increment = false)]
    id: i32,
    store_id: Uuid,
    key_check: Vec<u8>,
});

entity!(principal, "principals", {
    #[sea_orm(primary_key, auto_increment = false)]
    user_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    root: Vec<u8>,
    created_at: i64,
});

entity!(key_entry, "key_entries", {
    #[sea_orm(primary_key, auto_increment = false)]
    user_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    root: Vec<u8>,
    #[sea_orm(primary_key, auto_increment = false)]
    position: i64,
    entry: String,
});

entity!(principal_key, "principal_keys", {
    #[sea_orm(primary_key, auto_increment = false)]
    key_id: Vec<u8>,
    #[sea_orm(primary_key, auto_increment = false)]
    user_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    root: Vec<u8>,
});

entity!(space, "spaces", {
    #[sea_orm(primary_key, auto_increment = false)]
    id: Uuid,
    doc: Vec<u8>,
    kind: String,
    mode: String,
    creator_user_id: Uuid,
    creator_root: Vec<u8>,
    last_seq: i64,
    access_seq: Option<i64>,
    created_at: i64,
});

entity!(access_list, "access_lists", {
    #[sea_orm(primary_key, auto_increment = false)]
    space_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    seq: i64,
    list: String,
});

entity!(space_member, "space_members", {
    #[sea_orm(primary_key, auto_increment = false)]
    space_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    user_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    root: Vec<u8>,
    role: String,
    has_left: bool,
});

entity!(item, "items", {
    #[sea_orm(primary_key, auto_increment = false)]
    space_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    seq: i64,
    key_id: Vec<u8>,
    record_seq: i64,
    record: String,
    created_at: i64,
});

entity!(item_body, "item_bodies", {
    #[sea_orm(primary_key, auto_increment = false)]
    space_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    seq: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    mode: String,
    epoch: Option<i64>,
    body: Vec<u8>,
});
