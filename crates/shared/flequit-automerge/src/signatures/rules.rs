//! 取り込むときの判定（`accept`）: 変更を名乗る②が、その文書にその変更をしてよいか
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`「取り込むときの判定」

use flequit_model::types::id_types::UserId;
use flequit_model::types::project_types::MemberRole;
use serde_json::Value as Json;

use super::import::IncomingChange;
use super::verify::ChangeClaim;
use crate::DocumentType;
use crate::signing_roots::SIGNING_ROOTS_KEY;

/// 文書の種類ごとの判定を返す
pub fn document_rules(doc_type: &DocumentType) -> impl Fn(&IncomingChange<'_>) -> bool + use<> {
    let doc_type = doc_type.clone();
    move |change| accepts(&doc_type, change)
}

fn accepts(doc_type: &DocumentType, change: &IncomingChange) -> bool {
    // その文書の持ち主が引き受けた変更（署名の導入前の変更と、共有プロジェクトの所有者が保証する履歴）
    if change
        .adopted_by
        .iter()
        .zip(&change.adopted_states)
        .any(|(claim, state)| owns_document(doc_type, state, &claim.user))
    {
        return true;
    }
    change.claims.iter().any(|claim| {
        writes_only_as(claim, change.before, change.after)
            && may_write(
                doc_type,
                change.before,
                change.after,
                change.current,
                &claim.user,
            )
    })
}

/// 文書の持ち主（プロジェクトの所有者、プロフィール・個人設定の本人）か
fn owns_document(doc_type: &DocumentType, state: &Json, user: &UserId) -> bool {
    match doc_type {
        DocumentType::Project(_) => owner(state).as_deref() == Some(&user.to_string()),
        DocumentType::Profile(owner) | DocumentType::Preferences(owner) => owner == user,
        _ => false,
    }
}

/// `user` がこの変更をしてよいか。
///
/// 役割は依存先の時点か、取り込む前の手元の時点のどちらかで編集できればよい
/// （承認の前や閲覧者のときの変更は、承認・役割の変更の後に確かめ直すと通る）。
/// 所有者でないメンバーは、所有者・メンバー・起点の一覧・プロジェクトの削除を変えられない。
/// 例外は自分の退出で、役割によらず認める
fn may_write(
    doc_type: &DocumentType,
    before: &Json,
    after: &Json,
    current: &Json,
    user: &UserId,
) -> bool {
    match doc_type {
        DocumentType::Project(_) => match owner(before) {
            // 所有者がまだ決まっていない（プロジェクトを作っている途中の変更）: 決めるなら本人であること
            None => owner(after).is_none_or(|owner| owner == user.to_string()),
            Some(owner) if owner == user.to_string() => true,
            Some(_) => {
                let can_edit =
                    |state: &Json| member_role(state, user).is_some_and(MemberRole::can_edit_tasks);
                let owner_only = ["owner_id", "members", SIGNING_ROOTS_KEY, "deleted"];
                ((can_edit(before) || can_edit(current))
                    && owner_only
                        .iter()
                        .all(|key| before.get(key) == after.get(key)))
                    || only_leaves(before, after, user)
            }
        },
        DocumentType::Profile(owner) | DocumentType::Preferences(owner) => owner == user,
        _ => false,
    }
}

fn owner(state: &Json) -> Option<String> {
    state.get("owner_id")?.as_str().map(str::to_string)
}

/// プロジェクトのメンバーとしての役割（削除済みのメンバーは無し）
fn member_role(state: &Json, user: &UserId) -> Option<MemberRole> {
    let member = state.get("members")?.get(user.to_string())?;
    if member.get("deleted").and_then(Json::as_bool) == Some(true) {
        return None;
    }
    MemberRole::parse(&member.get("role")?.as_str()?.to_lowercase())
}

/// `user` が自分のメンバーの記録を削除済みにしただけの変更か
fn only_leaves(before: &Json, after: &Json, user: &UserId) -> bool {
    let key = user.to_string();
    if member_role(before, user).is_none() {
        return false;
    }
    let mut expected = before.clone();
    let mut left = after.clone();
    let (Some(old), Some(new)) = (
        member_record(&mut expected, &key),
        member_record(&mut left, &key),
    ) else {
        return false;
    };
    if new.get("deleted") != Some(&Json::Bool(true)) {
        return false;
    }
    for field in ["deleted", "updated_at", "updated_by"] {
        old.remove(field);
        new.remove(field);
    }
    expected == left
}

fn member_record<'a>(
    state: &'a mut Json,
    key: &str,
) -> Option<&'a mut serde_json::Map<String, Json>> {
    state.get_mut("members")?.get_mut(key)?.as_object_mut()
}

/// 変更の前後で中身が変わった記録（`updated_by` を持つもの）の作成者が、すべて名乗った②か
fn writes_only_as(claim: &ChangeClaim, before: &Json, after: &Json) -> bool {
    let user = claim.user.to_string();
    let mut ok = true;
    visit_changed_records(before, after, &mut |record| {
        if record.get("updated_by").and_then(Json::as_str) != Some(user.as_str()) {
            ok = false;
        }
    });
    ok
}

/// オブジェクト自身の値（入れ子のオブジェクトを除く）が `before` と違うか。
/// 中のタスクだけが変わったプロジェクトのように、入れ子だけの変化では作成者を問わない
fn own_fields_changed(before: &Json, after: &serde_json::Map<String, Json>) -> bool {
    let empty = serde_json::Map::new();
    let before = before.as_object().unwrap_or(&empty);
    let own = |map: &serde_json::Map<String, Json>| -> Vec<(String, Json)> {
        map.iter()
            .filter(|(_, value)| !value.is_object())
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    };
    own(before) != own(after)
}

/// `after` の中で、`before` の同じ場所と自身の値の違う、`updated_by` を持つオブジェクトを順に渡す
fn visit_changed_records(before: &Json, after: &Json, visit: &mut impl FnMut(&Json)) {
    if before == after {
        return;
    }
    let Json::Object(after_map) = after else {
        return;
    };
    if after_map.contains_key("updated_by") && own_fields_changed(before, after_map) {
        visit(after);
    }
    for (key, value) in after_map {
        if key == "updated_by" {
            continue;
        }
        let previous = before.get(key).unwrap_or(&Json::Null);
        visit_changed_records(previous, value, visit);
    }
}

/// 署名する文書: 他の端末や他の人と同期するもの。端末に閉じる文書（①、設定）には付けない
pub fn is_signable(doc_type: &DocumentType) -> bool {
    matches!(
        doc_type,
        DocumentType::Project(_) | DocumentType::Profile(_) | DocumentType::Preferences(_)
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::signatures::{KeyId, KeyRole};
    use flequit_model::types::id_types::ProjectId;

    fn claim(user: UserId) -> ChangeClaim {
        ChangeClaim {
            user,
            key: KeyId([0; 32]),
            role: KeyRole::Device,
        }
    }

    /// テストの間だけ使うので、中身は解放しない
    fn kept(state: Json) -> &'static Json {
        Box::leak(Box::new(state))
    }

    fn change(
        claims: Vec<ChangeClaim>,
        adopted_by: Vec<ChangeClaim>,
        before: Json,
        after: Json,
    ) -> IncomingChange<'static> {
        let (before, after) = (kept(before), kept(after));
        IncomingChange {
            hash: [0; 32],
            claims,
            adopted_states: adopted_by.iter().map(|_| after).collect(),
            adopted_by,
            current: before,
            before,
            after,
        }
    }

    fn project() -> DocumentType {
        DocumentType::Project(ProjectId::new())
    }

    #[test]
    fn the_owner_may_edit_a_project_and_a_stranger_may_not() {
        let owner = UserId::new();
        let stranger = UserId::new();
        let before = json!({"id": "p", "owner_id": owner.to_string()});
        let edit = |user: UserId| {
            json!({"id": "p", "owner_id": owner.to_string(),
                   "tasks": {"t": {"title": "x", "updated_by": user.to_string()}}})
        };
        let rules = document_rules(&project());
        assert!(rules(&change(
            vec![claim(owner)],
            vec![],
            before.clone(),
            edit(owner)
        )));
        assert!(!rules(&change(
            vec![claim(stranger)],
            vec![],
            before,
            edit(stranger)
        )));
    }

    #[test]
    fn an_editor_may_write_and_a_viewer_may_not() {
        let owner = UserId::new();
        let member = UserId::new();
        let rules = document_rules(&project());
        for (role, allowed) in [
            ("Editor", true),
            ("Viewer", false),
            ("commenter", false),
            ("Member", true),
        ] {
            let before = json!({"id": "p", "owner_id": owner.to_string(),
                                "members": {member.to_string(): {"role": role, "deleted": false}}});
            let mut after = before.clone();
            after["tasks"] = json!({"t": {"updated_by": member.to_string()}});
            assert_eq!(
                rules(&change(vec![claim(member)], vec![], before, after)),
                allowed,
                "role {role}"
            );
        }
    }

    #[test]
    fn a_member_may_not_change_the_members_or_the_owner() {
        let owner = UserId::new();
        let member = UserId::new();
        let rules = document_rules(&project());
        let before = json!({"id": "p", "owner_id": owner.to_string(),
                            "members": {member.to_string(): {"role": "editor", "deleted": false}}});
        let mut promoted = before.clone();
        promoted["members"][member.to_string()] =
            json!({"role": "owner", "deleted": false, "updated_by": member.to_string()});
        assert!(!rules(&change(
            vec![claim(member)],
            vec![],
            before.clone(),
            promoted
        )));
        let mut taken = before.clone();
        taken["owner_id"] = json!(member.to_string());
        assert!(!rules(&change(vec![claim(member)], vec![], before, taken)));
    }

    #[test]
    fn a_member_of_any_role_may_leave_but_not_touch_anything_else() {
        let owner = UserId::new();
        let member = UserId::new();
        let other = UserId::new();
        let rules = document_rules(&project());
        for role in ["editor", "viewer", "commenter"] {
            let before = json!({"id": "p", "owner_id": owner.to_string(), "members": {
                member.to_string(): {"role": role, "deleted": false, "updated_by": owner.to_string()},
                other.to_string(): {"role": "editor", "deleted": false, "updated_by": owner.to_string()},
            }});
            let mut left = before.clone();
            left["members"][member.to_string()] =
                json!({"role": role, "deleted": true, "updated_by": member.to_string()});
            let passes =
                |after: Json| rules(&change(vec![claim(member)], vec![], before.clone(), after));
            assert!(passes(left.clone()), "{role} leaves");

            let mut promoted = left.clone();
            promoted["members"][member.to_string()]["role"] = json!("owner");
            assert!(!passes(promoted), "{role} changes the role while leaving");

            let mut removed = left.clone();
            removed["members"][other.to_string()] =
                json!({"role": "editor", "deleted": true, "updated_by": member.to_string()});
            assert!(!passes(removed), "{role} removes someone else");

            // 退出した後に自分で戻ることはできない
            assert!(!rules(&change(
                vec![claim(member)],
                vec![],
                left,
                before.clone()
            )));
        }
    }

    #[test]
    fn only_the_owner_may_vouch_for_signing_roots() {
        let owner = UserId::new();
        let member = UserId::new();
        let rules = document_rules(&project());
        let before = json!({"id": "p", "owner_id": owner.to_string(),
                            "members": {member.to_string(): {"role": "editor"}}});
        for (author, allowed) in [(owner, true), (member, false)] {
            let mut after = before.clone();
            after[SIGNING_ROOTS_KEY] =
                json!({"x": {"root": "00", "updated_by": author.to_string()}});
            assert_eq!(
                rules(&change(vec![claim(author)], vec![], before.clone(), after)),
                allowed
            );
        }
    }

    #[test]
    fn the_owner_can_vouch_for_a_change_its_author_may_no_longer_make() {
        let owner = UserId::new();
        let gone = UserId::new();
        let rules = document_rules(&project());
        let before = json!({"id": "p", "owner_id": owner.to_string()});
        let mut after = before.clone();
        after["tasks"] = json!({"t": {"updated_by": gone.to_string()}});
        assert!(!rules(&change(
            vec![claim(gone)],
            vec![],
            before.clone(),
            after.clone()
        )));
        assert!(rules(&change(
            vec![claim(gone)],
            vec![claim(owner)],
            before,
            after
        )));
    }

    #[test]
    fn a_change_from_before_the_approval_passes_once_approved() {
        let owner = UserId::new();
        let member = UserId::new();
        let rules = document_rules(&project());
        let before = json!({"id": "p", "owner_id": owner.to_string()});
        let mut after = before.clone();
        after["tasks"] = json!({"t": {"updated_by": member.to_string()}});
        let mut pending = change(vec![claim(member)], vec![], before.clone(), after);
        assert!(!rules(&pending), "not a member yet");
        pending.current = kept(json!({"id": "p", "owner_id": owner.to_string(),
                                 "members": {member.to_string(): {"role": "editor", "deleted": false}}}));
        assert!(rules(&pending), "approved since");
    }

    #[test]
    fn a_member_may_edit_a_task_without_touching_the_project_author() {
        let owner = UserId::new();
        let member = UserId::new();
        let before = json!({"id": "p", "owner_id": owner.to_string(), "updated_by": owner.to_string(),
                            "members": {member.to_string(): {"role": "Editor"}}});
        let mut after = before.clone();
        after["tasks"] = json!({"t": {"updated_by": member.to_string()}});
        assert!(document_rules(&project())(&change(
            vec![claim(member)],
            vec![],
            before,
            after
        )));
    }

    #[test]
    fn a_change_may_not_name_someone_else_as_its_author() {
        let owner = UserId::new();
        let other = UserId::new();
        let before = json!({"id": "p", "owner_id": owner.to_string()});
        let after = json!({"id": "p", "owner_id": owner.to_string(),
                           "tasks": {"t": {"updated_by": other.to_string()}}});
        assert!(!document_rules(&project())(&change(
            vec![claim(owner)],
            vec![],
            before,
            after
        )));
    }

    #[test]
    fn creating_a_project_requires_owning_it() {
        let user = UserId::new();
        let other = UserId::new();
        let rules = document_rules(&project());
        let created = |owner: UserId| json!({"id": "p", "owner_id": owner.to_string(), "updated_by": user.to_string()});
        assert!(rules(&change(
            vec![claim(user)],
            vec![],
            json!({}),
            created(user)
        )));
        assert!(!rules(&change(
            vec![claim(user)],
            vec![],
            json!({}),
            created(other)
        )));
    }

    #[test]
    fn profiles_and_preferences_are_written_only_by_their_user() {
        let me = UserId::new();
        let other = UserId::new();
        for doc_type in [DocumentType::Profile(me), DocumentType::Preferences(me)] {
            let rules = document_rules(&doc_type);
            let after = |user: UserId| json!({"users": {"x": {"updated_by": user.to_string()}}});
            assert!(rules(&change(
                vec![claim(me)],
                vec![],
                json!({}),
                after(me)
            )));
            assert!(!rules(&change(
                vec![claim(other)],
                vec![],
                json!({}),
                after(other)
            )));
        }
    }

    #[test]
    fn an_adoption_counts_only_from_the_owner() {
        let owner = UserId::new();
        let other = UserId::new();
        let state = json!({"id": "p", "owner_id": owner.to_string()});
        let rules = document_rules(&project());
        assert!(rules(&change(
            vec![],
            vec![claim(owner)],
            json!({}),
            state.clone()
        )));
        assert!(!rules(&change(
            vec![],
            vec![claim(other)],
            json!({}),
            state
        )));
    }
}
