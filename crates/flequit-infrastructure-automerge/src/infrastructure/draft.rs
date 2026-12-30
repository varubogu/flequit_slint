//! メモリの中の文書に、ある時点から枝分かれした変更を 1 つ書く
//!
//! 同期サーバが、ブラウザの操作を文書に書くのに使う。ブラウザが見ていた時点から書くので、その後にほかの端末が
//! 直した項目を、ブラウザの古い値で戻さない。書く形は、端末のリポジトリと同じ。
//!
//! 設計: `docs/ja/develop/design/data/web-app.md`「書く」

use automerge::patches::PatchLog;
use automerge::transaction::{Transactable, Transaction};
use automerge::{ActorId, Automerge, Change, ChangeHash, ObjId, ObjType, ROOT, ReadDoc, Value};
use chrono::Utc;
use flequit_model::models::task_projects::member::Member;
use flequit_model::models::task_projects::project::Project;
use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
use flequit_model::models::task_projects::tag::Tag;
use flequit_model::models::task_projects::task::Task;
use flequit_model::models::task_projects::task_assignment::TaskAssignment;
use flequit_model::models::task_projects::task_list::TaskList;
use flequit_model::models::task_projects::task_recurrence::TaskRecurrence;
use flequit_model::models::task_projects::task_tag::TaskTag;
use flequit_model::models::user_preferences::tag_bookmark::TagBookmark;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{
    MemberId, ProjectId, RecurrenceRuleId, TagId, TaskId, TaskListId, UserId,
};
use flequit_model::types::project_types::MemberRole;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

use crate::errors::automerge_error::AutomergeError;
use crate::infrastructure::collection::{
    Collection, delete_entries, put_entries, read_collection, relation_key,
};
use crate::infrastructure::document::Document;
use crate::infrastructure::json::reconcile::reconcile_prop;
use crate::infrastructure::server_spaces::{SERVER_SPACES, ServerSpace};
use crate::infrastructure::signing_roots::{SIGNING_ROOTS, SigningRoot, signing_roots_of};
use crate::infrastructure::task_projects::contents::read_project;
use crate::infrastructure::task_projects::member::MEMBERS;
use crate::infrastructure::task_projects::project::project_fields;
use crate::infrastructure::task_projects::recurrence_rule::RECURRENCE_RULES;
use crate::infrastructure::task_projects::tag::TAGS;
use crate::infrastructure::task_projects::task::TASKS;
use crate::infrastructure::task_projects::task_assignments::TASK_ASSIGNMENTS;
use crate::infrastructure::task_projects::task_list::TASK_LISTS;
use crate::infrastructure::task_projects::task_recurrence::TASK_RECURRENCES;
use crate::infrastructure::task_projects::task_tag::TASK_TAGS;
use crate::infrastructure::user_preferences::tag_bookmark::TAG_BOOKMARKS;
use crate::infrastructure::users::user::USERS;
use crate::signatures::ChangeHash as SignedHash;

const UPDATED_BY: &str = "updated_by";

/// 書いている途中の変更。`user` が書いたものになる
pub struct Draft<'a> {
    pub(super) tx: Transaction<'a>,
    pub(super) user: UserId,
}

/// `base` の時点から枝分かれした変更を `doc` に足して返す。何も変わらなければ `None`
///
/// `write` が失敗したら何も足さない。`base` は `doc` にある変更だけを指すこと。
pub fn write_at(
    doc: &mut Automerge,
    base: &[ChangeHash],
    user: UserId,
    write: impl FnOnce(&mut Draft<'_>) -> Result<(), AutomergeError>,
) -> Result<Option<Change>, AutomergeError> {
    if base
        .iter()
        .any(|hash| doc.get_change_meta_by_hash(hash).is_none())
    {
        return Err(AutomergeError::NotFound("the version to write at".into()));
    }
    // 同じ文書に並行して書いても、書き手の連番が重ならないようにする
    doc.set_actor(ActorId::random());
    let hash = {
        let tx = doc.transaction_at(PatchLog::null(), base);
        let mut draft = Draft { tx, user };
        // 失敗したときは、`tx` が捨てられて元に戻る
        write(&mut draft)?;
        draft.tx.commit().0
    };
    Ok(hash.and_then(|hash| doc.get_change_by_hash(&hash)))
}

impl Document {
    /// [`write_at`] を、この文書に行う
    pub fn write_at(
        &self,
        base: &[SignedHash],
        user: UserId,
        write: impl FnOnce(&mut Draft<'_>) -> Result<(), AutomergeError>,
    ) -> Result<bool, AutomergeError> {
        let base: Vec<ChangeHash> = base.iter().map(|hash| ChangeHash(*hash)).collect();
        self.handle
            .with_doc_mut(|doc| write_at(doc, &base, user, write))
            .map(|change| change.is_some())
    }
}

impl Draft<'_> {
    /// まだ何も無い文書に、`user` の所有するプロジェクトを作る
    pub fn create_project(&mut self, project: &Project) -> Result<(), AutomergeError> {
        self.write_project(&Project {
            owner_id: Some(self.user),
            updated_by: self.user,
            ..project.clone()
        })
    }

    /// プロジェクトの基本情報。作成時の値と所有者は変えない
    pub fn put_project(&mut self, project: &Project) -> Result<(), AutomergeError> {
        let existing = read_project(&self.tx)?.ok_or_else(|| missing("the project"))?;
        self.write_project(&Project {
            id: existing.id,
            owner_id: existing.owner_id,
            created_at: existing.created_at,
            updated_by: self.user,
            ..project.clone()
        })
    }

    pub(super) fn write_project(&mut self, project: &Project) -> Result<(), AutomergeError> {
        for (key, value) in &project_fields(project)? {
            reconcile_prop(&mut self.tx, &ROOT, key, value)?;
        }
        Ok(())
    }

    pub fn put_task_list(&mut self, task_list: &TaskList) -> Result<(), AutomergeError> {
        self.put(&TASK_LISTS, task_list.id.to_string(), task_list)
    }

    pub fn remove_task_list(&mut self, id: &TaskListId) -> Result<(), AutomergeError> {
        self.remove(&TASK_LISTS, id.to_string())
    }

    pub fn put_tag(&mut self, tag: &Tag) -> Result<(), AutomergeError> {
        self.put(&TAGS, tag.id.to_string(), tag)
    }

    pub fn remove_tag(&mut self, id: &TagId) -> Result<(), AutomergeError> {
        self.remove(&TAGS, id.to_string())
    }

    pub fn put_task(&mut self, task: &Task) -> Result<(), AutomergeError> {
        self.put(&TASKS, task.id.to_string(), task)
    }

    pub fn remove_task(&mut self, id: &TaskId) -> Result<(), AutomergeError> {
        self.remove(&TASKS, id.to_string())
    }

    pub fn put_recurrence_rule(&mut self, rule: &RecurrenceRule) -> Result<(), AutomergeError> {
        self.put(&RECURRENCE_RULES, rule.id.to_string(), rule)
    }

    pub fn remove_recurrence_rule(&mut self, id: &RecurrenceRuleId) -> Result<(), AutomergeError> {
        self.remove(&RECURRENCE_RULES, id.to_string())
    }

    pub fn put_task_tag(&mut self, relation: &TaskTag) -> Result<(), AutomergeError> {
        let key = relation_key(&relation.task_id.to_string(), &relation.tag_id.to_string());
        self.put(&TASK_TAGS, key, relation)
    }

    pub fn remove_task_tag(&mut self, task: &TaskId, tag: &TagId) -> Result<(), AutomergeError> {
        self.remove(
            &TASK_TAGS,
            relation_key(&task.to_string(), &tag.to_string()),
        )
    }

    pub fn put_task_assignment(&mut self, relation: &TaskAssignment) -> Result<(), AutomergeError> {
        let key = relation_key(&relation.task_id.to_string(), &relation.user_id.to_string());
        self.put(&TASK_ASSIGNMENTS, key, relation)
    }

    pub fn remove_task_assignment(
        &mut self,
        task: &TaskId,
        user: &UserId,
    ) -> Result<(), AutomergeError> {
        self.remove(
            &TASK_ASSIGNMENTS,
            relation_key(&task.to_string(), &user.to_string()),
        )
    }

    pub fn put_task_recurrence(&mut self, relation: &TaskRecurrence) -> Result<(), AutomergeError> {
        self.put(&TASK_RECURRENCES, relation.task_id.to_string(), relation)
    }

    pub fn remove_task_recurrence(&mut self, task: &TaskId) -> Result<(), AutomergeError> {
        self.remove(&TASK_RECURRENCES, task.to_string())
    }

    /// メンバーの役割を決める（`None` なら外す）。書く前にもメンバーだったなら `true`
    pub fn set_member(
        &mut self,
        user: &UserId,
        role: Option<MemberRole>,
    ) -> Result<bool, AutomergeError> {
        let now = Utc::now();
        let existing = read_collection(&self.tx, &MEMBERS)?
            .into_iter()
            .find(|member| member.user_id == *user);
        let was_member = existing.as_ref().is_some_and(|member| !member.deleted);
        let member = match (existing, role) {
            (Some(member), Some(role)) if was_member && member.role == role => return Ok(true),
            (_, None) if !was_member => return Ok(false),
            (Some(member), role) => Member {
                role: role.unwrap_or(member.role),
                deleted: role.is_none(),
                updated_at: now,
                ..member
            },
            (None, role) => Member {
                id: MemberId::new(),
                user_id: *user,
                role: role.ok_or_else(|| missing("the member"))?,
                joined_at: now,
                updated_at: now,
                deleted: false,
                updated_by: self.user,
            },
        };
        self.put(&MEMBERS, user.to_string(), &member)?;
        Ok(was_member)
    }

    /// メンバーどうしが互いの変更を確かめるための起点を書く。`root` が無ければ、すでにあるものを使う
    ///
    /// 1 度書いた起点は変えない。
    pub fn vouch_for(
        &mut self,
        user: &UserId,
        root: Option<&str>,
    ) -> Result<String, AutomergeError> {
        let written = signing_roots_of(&self.tx)?
            .into_iter()
            .find(|entry| entry.user_id == *user)
            .map(|entry| entry.root);
        match (written, root) {
            (Some(written), Some(root)) if written != root => {
                Err(AutomergeError::InvalidOperation(
                    "the keys of the member are not the known ones".into(),
                ))
            }
            (Some(written), _) => Ok(written),
            (None, None) => Err(missing("the keys of the member")),
            (None, Some(root)) => {
                let entry = SigningRoot {
                    user_id: *user,
                    root: root.into(),
                    updated_at: Utc::now(),
                    updated_by: self.user,
                };
                self.put(&SIGNING_ROOTS, user.to_string(), &entry)?;
                Ok(root.into())
            }
        }
    }

    /// 自分のプロフィール。鍵の一覧と作成日時は変えない
    pub fn put_user(&mut self, user: &User) -> Result<(), AutomergeError> {
        let existing = read_collection(&self.tx, &USERS)?
            .into_iter()
            .find(|existing| existing.id == self.user)
            .ok_or_else(|| missing("the user"))?;
        let user = User {
            id: existing.id,
            created_at: existing.created_at,
            signing_root: existing.signing_root,
            signing_keys: existing.signing_keys,
            ..user.clone()
        };
        self.put(&USERS, user.id.to_string(), &user)
    }

    /// まだ何も無い文書に、`user` のプロフィールを、鍵の一覧ごと作る
    pub fn create_user(&mut self, user: &User) -> Result<(), AutomergeError> {
        let user = User {
            id: self.user,
            ..user.clone()
        };
        self.put(&USERS, user.id.to_string(), &user)
    }

    /// 自分のプロフィールの鍵の一覧に、足りない項目を足す
    pub fn add_signing_keys(&mut self, entries: &[String]) -> Result<(), AutomergeError> {
        let mut user = read_collection(&self.tx, &USERS)?
            .into_iter()
            .find(|existing| existing.id == self.user)
            .ok_or_else(|| missing("the user"))?;
        let known = user.signing_keys.len();
        for entry in entries {
            if !user.signing_keys.contains(entry) {
                user.signing_keys.push(entry.clone());
            }
        }
        if user.signing_keys.len() == known {
            return Ok(());
        }
        user.updated_at = Utc::now();
        self.put(&USERS, user.id.to_string(), &user)
    }

    /// まだ何も無い文書に、空の個人設定を作る
    pub fn create_preferences(&mut self) -> Result<(), AutomergeError> {
        self.map_in(&ROOT, TAG_BOOKMARKS).map(drop)
    }

    /// 自分の個人設定に、参加を頼んだ置き場を書く
    pub fn put_server_space(&mut self, entry: &ServerSpace) -> Result<(), AutomergeError> {
        self.put(&SERVER_SPACES, entry.space_id.to_string(), entry)
    }

    pub fn put_tag_bookmark(&mut self, bookmark: &TagBookmark) -> Result<(), AutomergeError> {
        let bookmark = TagBookmark {
            user_id: self.user,
            ..bookmark.clone()
        };
        let all = self.map_in(&ROOT, TAG_BOOKMARKS)?;
        let project = self.map_in(&all, &bookmark.project_id.to_string())?;
        let entry = serde_json::to_value(&bookmark)?;
        reconcile_prop(&mut self.tx, &project, &bookmark.tag_id.to_string(), &entry)?;
        Ok(())
    }

    pub fn remove_tag_bookmark(
        &mut self,
        project: &ProjectId,
        tag: &TagId,
    ) -> Result<(), AutomergeError> {
        let mut parent = ROOT;
        for key in [TAG_BOOKMARKS.to_string(), project.to_string()] {
            match self.tx.get(&parent, key)? {
                Some((Value::Object(ObjType::Map), map)) => parent = map,
                _ => return Ok(()),
            }
        }
        let tag = tag.to_string();
        if self.tx.get(&parent, tag.as_str())?.is_some() {
            self.tx.delete(&parent, tag)?;
        }
        Ok(())
    }

    /// 書いた人は、`entity` が何と言っていても `user` にする
    pub(super) fn put<T: DeserializeOwned>(
        &mut self,
        collection: &Collection<T>,
        key: String,
        entity: &impl Serialize,
    ) -> Result<(), AutomergeError> {
        let mut entry = serde_json::to_value(entity)?;
        entry[UPDATED_BY] = Json::String(self.user.to_string());
        put_entries(
            &mut self.tx,
            collection,
            &serde_json::Map::from_iter([(key, entry)]),
        )
    }

    pub(super) fn remove<T: DeserializeOwned>(
        &mut self,
        collection: &Collection<T>,
        key: String,
    ) -> Result<(), AutomergeError> {
        delete_entries(&mut self.tx, collection, &[key]).map(drop)
    }

    /// `parent` の `key` の Map。無ければ作る
    fn map_in(&mut self, parent: &ObjId, key: &str) -> Result<ObjId, AutomergeError> {
        match self.tx.get(parent, key)? {
            Some((Value::Object(ObjType::Map), map)) => Ok(map),
            _ => Ok(self.tx.put_object(parent, key, ObjType::Map)?),
        }
    }
}

fn missing(what: &str) -> AutomergeError {
    AutomergeError::NotFound(what.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::json::read::read_map;
    use crate::infrastructure::task_projects::contents::ProjectRecords;
    use crate::infrastructure::users::user::user_in;

    /// 基本情報だけのプロジェクト
    fn project(owner: UserId) -> (Automerge, Project) {
        let project = Project {
            id: ProjectId::new(),
            name: "Trip".into(),
            description: None,
            color: None,
            order_index: 0,
            is_archived: false,
            status: None,
            owner_id: Some(owner),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            deleted: false,
            updated_by: owner,
        };
        let mut doc = Automerge::new();
        let mut tx = doc.transaction();
        for (key, value) in &project_fields(&project).unwrap() {
            reconcile_prop(&mut tx, &ROOT, key, value).unwrap();
        }
        tx.commit();
        (doc, project)
    }

    fn tag(name: &str, order: i32) -> Tag {
        Tag {
            id: TagId::new(),
            name: name.into(),
            color: None,
            order_index: Some(order),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            deleted: false,
            updated_by: UserId::new(),
        }
    }

    fn records(doc: &Automerge) -> ProjectRecords {
        ProjectRecords::read(doc).unwrap().unwrap()
    }

    #[test]
    fn a_change_from_an_old_version_leaves_newer_fields_alone() {
        let (ann, bob) = (UserId::new(), UserId::new());
        let (mut doc, _) = project(ann);
        let first = tag("a", 1);
        let base = doc.get_heads();
        write_at(&mut doc, &base, ann, |draft| draft.put_tag(&first)).unwrap();
        let seen = doc.get_heads();

        // Bob が名前を直した後に、それを見ていない Ann が順番を直す
        let mut renamed = first.clone();
        renamed.name = "b".into();
        write_at(&mut doc, &seen, bob, |draft| draft.put_tag(&renamed)).unwrap();
        let mut moved = first.clone();
        moved.order_index = Some(2);
        let change = write_at(&mut doc, &seen, ann, |draft| draft.put_tag(&moved))
            .unwrap()
            .unwrap();

        assert_eq!(change.deps(), seen);
        let tags = records(&doc).tags;
        assert_eq!((&*tags[0].name, tags[0].order_index), ("b", Some(2)));
        assert_eq!(doc.get_heads().len(), 2);
    }

    #[test]
    fn what_makes_someone_the_owner_or_the_author_is_not_up_to_the_writer() {
        let (ann, bob) = (UserId::new(), UserId::new());
        let (mut doc, before) = project(ann);
        let member = Member {
            id: Default::default(),
            user_id: bob,
            role: flequit_model::types::project_types::MemberRole::Editor,
            joined_at: Utc::now(),
            updated_at: Utc::now(),
            deleted: false,
            updated_by: ann,
        };
        let mut tx = doc.transaction();
        let entry = serde_json::to_value(&member).unwrap();
        let members = tx.put_object(ROOT, "members", ObjType::Map).unwrap();
        reconcile_prop(&mut tx, &members, &bob.to_string(), &entry).unwrap();
        tx.commit();

        let base = doc.get_heads();
        let wanted = Project {
            id: ProjectId::new(),
            name: "Mine".into(),
            owner_id: Some(bob),
            updated_by: ann,
            ..before.clone()
        };
        write_at(&mut doc, &base, bob, |draft| draft.put_project(&wanted)).unwrap();
        let after = records(&doc);
        assert_eq!(
            (after.project.id, after.project.owner_id),
            (before.id, Some(ann))
        );
        assert_eq!(
            (&*after.project.name, after.project.updated_by),
            ("Mine", bob)
        );
        assert_eq!(after.members.len(), 1);
    }

    #[test]
    fn a_profile_keeps_its_keys() {
        let ann = UserId::new();
        let user = User {
            id: ann,
            handle_id: "ann".into(),
            display_name: "Ann".into(),
            email: None,
            avatar_url: None,
            bio: None,
            timezone: None,
            is_active: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            deleted: false,
            updated_by: ann,
            signing_root: Some("root".into()),
            signing_keys: vec!["key".into()],
        };
        let mut doc = Automerge::new();
        let mut tx = doc.transaction();
        let users = tx.put_object(ROOT, "users", ObjType::Map).unwrap();
        let entry = serde_json::to_value(&user).unwrap();
        reconcile_prop(&mut tx, &users, &ann.to_string(), &entry).unwrap();
        tx.commit();

        let base = doc.get_heads();
        let wanted = User {
            display_name: "Anna".into(),
            signing_root: None,
            signing_keys: Vec::new(),
            ..user
        };
        write_at(&mut doc, &base, ann, |draft| draft.put_user(&wanted)).unwrap();
        let after = user_in(&doc, &ann).unwrap().unwrap();
        assert_eq!(after.display_name, "Anna");
        assert_eq!(after.signing_root.as_deref(), Some("root"));
        assert_eq!(after.signing_keys, ["key"]);
        // ほかの人のプロフィールには書けない
        let stranger = UserId::new();
        let refused = write_at(&mut doc, &base, stranger, |draft| draft.put_user(&wanted));
        assert!(matches!(refused, Err(AutomergeError::NotFound(_))));
    }

    #[test]
    fn a_failed_or_empty_write_leaves_nothing() {
        let ann = UserId::new();
        let (mut doc, _) = project(ann);
        let before = doc.save();
        let base = doc.get_heads();

        let failed = write_at(&mut doc, &base, ann, |draft| {
            draft.put_tag(&tag("a", 1))?;
            Err(missing("something"))
        });
        assert!(failed.is_err());
        let nothing = write_at(&mut doc, &base, ann, |draft| {
            draft.remove_tag(&TagId::new())?;
            draft.remove_tag_bookmark(&ProjectId::new(), &TagId::new())
        });
        assert!(nothing.unwrap().is_none());
        let unknown = write_at(&mut doc, &[ChangeHash([9; 32])], ann, |_| Ok(()));
        assert!(matches!(unknown, Err(AutomergeError::NotFound(_))));
        assert_eq!(doc.save(), before);
    }

    /// 時点を指定した書き込みの結果は、その時点までの変更だけの文書に書いたときと同じになる
    #[test]
    fn writing_at_a_version_matches_writing_to_a_copy_of_that_version() {
        let ann = UserId::new();
        // 乱数の代わりの、決まった並び
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |limit: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % limit as u64) as usize
        };
        let (mut doc, _) = project(ann);
        let tags: Vec<Tag> = (0..5).map(|order| tag("t", order)).collect();
        let mut versions = vec![doc.get_heads()];
        for step in 0..150 {
            let base = versions[next(versions.len())].clone();
            let mut entity = tags[next(tags.len())].clone();
            entity.name = format!("name {}", next(6));
            entity.color = (next(2) == 0).then(|| format!("color {}", next(3)));
            let is_removal = next(5) == 0;
            let write = |draft: &mut Draft<'_>| match is_removal {
                true => draft.remove_tag(&entity.id),
                false => draft.put_tag(&entity),
            };

            let mut copy = Automerge::new();
            let after: Vec<ChangeHash> = doc
                .get_changes_meta(&base)
                .iter()
                .map(|change| change.hash)
                .collect();
            let known: Vec<Change> = doc
                .get_changes(&[])
                .into_iter()
                .filter(|change| !after.contains(&change.hash()))
                .collect();
            copy.apply_changes(known).unwrap();
            assert_eq!(copy.get_heads(), base);
            let seen_there = write_at(&mut copy, &base, ann, write).unwrap();

            let made = write_at(&mut doc, &base, ann, write).unwrap();
            assert_eq!(made.is_some(), seen_there.is_some(), "step {step}");
            let Some(made) = made else { continue };
            assert_eq!(made.deps(), base);
            // 受け取った端末は、送った変更だけから同じ文書を作る
            let mut received = Automerge::new();
            let sent = doc.get_changes(&[]).into_iter();
            let sent = sent.map(|change| Change::from_bytes(change.raw_bytes().to_vec()).unwrap());
            received.apply_changes(sent).unwrap();
            assert_eq!(read_map(&received, &ROOT), read_map(&doc, &ROOT));
            // 枝だけを見た結果も、写しに書いたときと同じ
            let mut branch = Automerge::new();
            let after: Vec<ChangeHash> = doc
                .get_changes_meta(&[made.hash()])
                .iter()
                .map(|change| change.hash)
                .collect();
            let of_branch = doc.get_changes(&[]).into_iter();
            branch
                .apply_changes(of_branch.filter(|change| !after.contains(&change.hash())))
                .unwrap();
            assert_eq!(
                read_map(&branch, &ROOT),
                read_map(&copy, &ROOT),
                "step {step}"
            );
            versions.push(vec![made.hash()]);
            versions.push(doc.get_heads());
        }
    }
}
