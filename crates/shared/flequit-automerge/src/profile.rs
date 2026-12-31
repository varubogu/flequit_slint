//! ②（公開用ユーザーアカウント）のプロフィールの文書の形

use automerge::Automerge;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::UserId;

use crate::ContentError;
use crate::collection::{Collection, read_collection};

/// プロフィールの文書の中身。1 つの文書には、その②の 1 件だけが入る
pub const USERS: Collection<User> = Collection::new("users", |user| user.id.to_string());

/// メモリの中のプロフィールの文書にある、`id` の②
pub fn user_in(doc: &Automerge, id: &UserId) -> Result<Option<User>, ContentError> {
    Ok(read_collection(doc, &USERS)?
        .into_iter()
        .find(|user| user.id == *id))
}
