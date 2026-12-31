//! 以前の `user.automerge` から②ごとの文書への移し替え
//!
//! 以前は全員のプロフィール（`users`）と個人設定（`user_preferences.{user_id}.tag_bookmarks`）を
//! 1 つの文書に入れていた。共有するプロフィールと自分の端末に閉じる個人設定を分けるため、
//! ②ごとの `profile_{user_id}.automerge` と `preferences_{user_id}.automerge` へ移す。
//!
//! 設計: `docs/ja/develop/design/data/automerge-repo-dataflow.md` §2

use std::collections::HashMap;

use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use flequit_model::types::id_types::UserId;
use flequit_repository::RepositoryError;

use crate::infrastructure::document_manager::DocumentManager;
use flequit_automerge::DocumentType;
use flequit_automerge::profile::USERS;

/// 以前の文書の個人設定: `{user_id: {"tag_bookmarks": {project_id: {tag_id: bookmark}}}}`。
/// 以前の削除が残した null は読み飛ばす
type LegacyPreferences =
    HashMap<String, HashMap<String, HashMap<String, HashMap<String, Option<TagBookmark>>>>>;

/// `user.automerge` が残っていれば中身を②ごとの文書へ移し、`.deleted/` へ移す
///
/// 移し先にすでにある項目は上書きしない（移し替えの途中で止まり、その後に新しい形で書いた分を守る）。
/// 全部を移し終えてから元の文書を動かすので、途中で止まっても次の起動でやり直せる。
pub(crate) async fn migrate_legacy_user_document(
    manager: &mut DocumentManager,
) -> Result<(), RepositoryError> {
    if !manager.has_legacy_user_document() {
        return Ok(());
    }
    let legacy = manager.get_or_create(&DocumentType::LegacyUser).await?;

    let users = legacy.load_collection(&USERS).await?;
    for user in &users {
        let profile = manager
            .get_or_create(&DocumentType::Profile(user.id))
            .await?;
        if profile
            .load_entry(&USERS, &user.id.to_string())
            .await?
            .is_none()
        {
            profile.put_entry(&USERS, user).await?;
        }
    }

    let preferences: Option<LegacyPreferences> = manager
        .load_data_at_nested_path(&DocumentType::LegacyUser, &["user_preferences"])
        .await?;
    let mut bookmarks = 0usize;
    for (user_id, sections) in preferences.unwrap_or_default() {
        let Ok(user_id) = UserId::try_from_str(&user_id) else {
            tracing::warn!(%user_id, "skipping preferences of a user id that is not a UUID");
            continue;
        };
        let Some(projects) = sections.get("tag_bookmarks") else {
            continue;
        };
        for (project_id, tags) in projects {
            for (tag_id, bookmark) in tags {
                let Some(bookmark) = bookmark else { continue };
                let path = ["tag_bookmarks", project_id.as_str(), tag_id.as_str()];
                let existing: Option<TagBookmark> = manager
                    .load_data_at_nested_path(&DocumentType::Preferences(user_id), &path)
                    .await?;
                if existing.is_none() {
                    manager
                        .save_data_at_nested_path(
                            &DocumentType::Preferences(user_id),
                            &path,
                            bookmark,
                        )
                        .await?;
                    bookmarks += 1;
                }
            }
        }
    }

    manager.delete(DocumentType::LegacyUser)?;
    tracing::info!(
        users = users.len(),
        bookmarks,
        "moved user.automerge into per-user profile and preferences documents"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
    use flequit_model::models::users::user::User;
    use flequit_model::types::id_types::{ProjectId, TagBookmarkId, TagId, UserId};
    use tempfile::TempDir;
    use tokio::sync::Mutex;

    use super::super::user::UserLocalAutomergeRepository;
    use crate::infrastructure::document_manager::DocumentManager;
    use crate::infrastructure::user_preferences::tag_bookmark::TagBookmarkLocalAutomergeRepository;
    use flequit_automerge::DocumentType;
    use flequit_automerge::profile::USERS;

    fn user(handle: &str) -> User {
        let id = UserId::new();
        let now = Utc::now();
        User {
            id,
            handle_id: handle.to_string(),
            display_name: handle.to_string(),
            email: None,
            avatar_url: None,
            bio: None,
            timezone: None,
            is_active: true,
            created_at: now,
            updated_at: now,
            deleted: false,
            updated_by: id,
            signing_root: None,
            signing_keys: Vec::new(),
        }
    }

    fn bookmark(user_id: UserId) -> TagBookmark {
        let now = Utc::now();
        TagBookmark {
            id: TagBookmarkId::new(),
            user_id,
            project_id: ProjectId::new(),
            tag_id: TagId::new(),
            order_index: 0,
            created_at: now,
            updated_at: now,
        }
    }

    /// 以前の形の `user.automerge` を書く
    async fn write_legacy(dir: &TempDir, users: &[User], bookmark: &TagBookmark) {
        let mut manager = DocumentManager::new(dir.path()).unwrap();
        let legacy = manager
            .get_or_create(&DocumentType::LegacyUser)
            .await
            .unwrap();
        for user in users {
            legacy.put_entry(&USERS, user).await.unwrap();
        }
        let path = [
            "user_preferences",
            &bookmark.user_id.to_string(),
            "tag_bookmarks",
            &bookmark.project_id.to_string(),
            &bookmark.tag_id.to_string(),
        ];
        manager
            .save_data_at_nested_path(&DocumentType::LegacyUser, &path, bookmark)
            .await
            .unwrap();
        // ファイルへ書き出させてから閉じる
        manager
            .stop_handle()
            .stop(std::time::Duration::from_secs(5));
    }

    #[tokio::test]
    async fn the_old_user_document_is_split_per_user_and_retired() {
        let dir = TempDir::new().unwrap();
        let me = user("me");
        let other = user("other");
        let pinned = bookmark(me.id);
        write_legacy(&dir, &[me.clone(), other.clone()], &pinned).await;
        assert!(dir.path().join("user.automerge").exists());

        let manager = Arc::new(Mutex::new(DocumentManager::new(dir.path()).unwrap()));
        let users = UserLocalAutomergeRepository::new_with_manager(Arc::clone(&manager))
            .await
            .unwrap();
        let bookmarks = TagBookmarkLocalAutomergeRepository::new_with_manager(Arc::clone(&manager))
            .await
            .unwrap();

        let mut found: Vec<String> = users
            .list_users()
            .await
            .unwrap()
            .into_iter()
            .map(|user| user.handle_id)
            .collect();
        found.sort();
        assert_eq!(found, ["me", "other"]);
        let moved = bookmarks
            .find_by_id(&me.id, &pinned.project_id, &pinned.tag_id)
            .await
            .unwrap()
            .expect("the bookmark moved to the preferences document");
        assert_eq!(moved.id, pinned.id);
        assert!(
            bookmarks.find_by_user(&other.id).await.unwrap().is_empty(),
            "another user's preferences stay empty"
        );

        assert!(!dir.path().join("user.automerge").exists());
        assert!(dir.path().join(".deleted").join("user.automerge").exists());
    }

    #[tokio::test]
    async fn profiles_and_preferences_live_in_separate_documents() {
        let dir = TempDir::new().unwrap();
        let manager = Arc::new(Mutex::new(DocumentManager::new(dir.path()).unwrap()));
        let users = UserLocalAutomergeRepository::new_with_manager(Arc::clone(&manager))
            .await
            .unwrap();
        let bookmarks = TagBookmarkLocalAutomergeRepository::new_with_manager(Arc::clone(&manager))
            .await
            .unwrap();
        let me = user("me");
        users.set_user(&me).await.unwrap();
        bookmarks.create(&bookmark(me.id)).await.unwrap();

        let mut manager = manager.lock().await;
        let profile = manager
            .get_or_create(&DocumentType::Profile(me.id))
            .await
            .unwrap();
        let preferences = manager
            .get_or_create(&DocumentType::Preferences(me.id))
            .await
            .unwrap();
        let profile_json =
            serde_json::to_string(&profile.export_document_as_json().await.unwrap()).unwrap();
        let preferences_json =
            serde_json::to_string(&preferences.export_document_as_json().await.unwrap()).unwrap();
        assert!(profile_json.contains("\"me\""));
        assert!(
            !profile_json.contains("tag_bookmarks"),
            "the shared profile carries no preferences"
        );
        assert!(preferences_json.contains("tag_bookmarks"));
        assert!(
            !preferences_json.contains("handle_id"),
            "preferences carry no profile"
        );
    }

    #[tokio::test]
    async fn reading_an_unknown_user_creates_no_document() {
        let dir = TempDir::new().unwrap();
        let users = UserLocalAutomergeRepository::new(dir.path().to_path_buf())
            .await
            .unwrap();
        assert!(
            users
                .get_user(&UserId::new().to_string())
                .await
                .unwrap()
                .is_none()
        );
        assert!(users.list_users().await.unwrap().is_empty());
    }
}
