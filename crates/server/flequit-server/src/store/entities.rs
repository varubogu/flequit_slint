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
    payer_user_id: Option<Uuid>,
    payer_root: Option<Vec<u8>>,
    stored_bytes: i64,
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

entity!(login_account, "login_accounts", {
    #[sea_orm(primary_key, auto_increment = false)]
    id: Uuid,
    email: Option<String>,
    password_hash: Option<String>,
    user_id: Option<Uuid>,
    root: Option<Vec<u8>>,
    created_at: i64,
});

entity!(login_identity, "login_identities", {
    #[sea_orm(primary_key, auto_increment = false)]
    id: Uuid,
    account_id: Uuid,
    issuer: String,
    subject: String,
    label: String,
    created_at: i64,
    last_used_at: Option<i64>,
});

entity!(passkey, "passkeys", {
    #[sea_orm(primary_key, auto_increment = false)]
    id: Uuid,
    account_id: Uuid,
    credential_id: Vec<u8>,
    public_key: Vec<u8>,
    counter: i64,
    name: String,
    created_at: i64,
    last_used_at: Option<i64>,
    approves_browsers: bool,
});

entity!(login_attempt, "login_attempts", {
    #[sea_orm(primary_key, auto_increment = false)]
    email_hash: Vec<u8>,
    failures: i64,
    blocked_until: i64,
});

entity!(one_time_token, "one_time_tokens", {
    #[sea_orm(primary_key, auto_increment = false)]
    hash: Vec<u8>,
    purpose: String,
    payload: String,
    expires_at: i64,
});

entity!(session, "sessions", {
    #[sea_orm(primary_key, auto_increment = false)]
    id: Uuid,
    account_id: Uuid,
    device_id: Uuid,
    device_name: String,
    device_key: Option<Vec<u8>>,
    created_at: i64,
    last_used_at: i64,
    expires_at: i64,
    is_browser: bool,
    browser_code: Option<String>,
    approved_at: Option<i64>,
    passkey_id: Option<Uuid>,
});

entity!(refresh_token, "refresh_tokens", {
    #[sea_orm(primary_key, auto_increment = false)]
    hash: Vec<u8>,
    session_id: Uuid,
    is_used: bool,
    created_at: i64,
});

entity!(device_request, "device_requests", {
    #[sea_orm(primary_key, auto_increment = false)]
    session_id: Uuid,
    receive_key: String,
    created_at: i64,
});

entity!(server_secret, "server_secrets", {
    #[sea_orm(primary_key, auto_increment = false)]
    name: String,
    value: Vec<u8>,
});

entity!(key_wrap, "key_wraps", {
    #[sea_orm(primary_key, auto_increment = false)]
    space_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    recipient: Vec<u8>,
    wrap: Vec<u8>,
});

entity!(previous_key, "previous_keys", {
    #[sea_orm(primary_key, auto_increment = false)]
    space_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    epoch: i64,
    sealed: Vec<u8>,
});

entity!(member_request, "member_requests", {
    #[sea_orm(primary_key, auto_increment = false)]
    space_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    user_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    root: Vec<u8>,
    display_name: String,
    created_at: i64,
});

entity!(content_state, "content_state", {
    #[sea_orm(primary_key, auto_increment = false)]
    id: i32,
    content: String,
    target: String,
    is_paused: bool,
    worker: Option<Uuid>,
    worker_until: i64,
    problem: Option<String>,
});

entity!(space_change, "space_changes", {
    #[sea_orm(primary_key, auto_increment = false)]
    space_id: Uuid,
    token: Uuid,
    target: String,
    stage: String,
    access_seq: i64,
    preparation: String,
    copied_seq: i64,
    verified_seq: i64,
    has_failed: bool,
    problem: Option<String>,
    switched_at: Option<i64>,
});

entity!(calendar_feed, "calendar_feeds", {
    #[sea_orm(primary_key, auto_increment = false)]
    id: Uuid,
    token_hash: Vec<u8>,
    user_id: Uuid,
    root: Vec<u8>,
    settings: Vec<u8>,
    created_at: i64,
    last_fetched_at: Option<i64>,
});

entity!(assembled_document, "assembled_documents", {
    #[sea_orm(primary_key, auto_increment = false)]
    space_id: Uuid,
    seq: i64,
    body: Vec<u8>,
});

entity!(web_key, "web_keys", {
    #[sea_orm(primary_key, auto_increment = false)]
    user_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    root: Vec<u8>,
    secret: Vec<u8>,
    created_at: i64,
});

entity!(web_write, "web_writes", {
    #[sea_orm(primary_key, auto_increment = false)]
    user_id: Uuid,
    #[sea_orm(primary_key, auto_increment = false)]
    root: Vec<u8>,
    #[sea_orm(primary_key, auto_increment = false)]
    id: Uuid,
    digest: Vec<u8>,
    changes: String,
    created_at: i64,
});
