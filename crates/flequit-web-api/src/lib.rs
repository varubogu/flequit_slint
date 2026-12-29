//! ブラウザとサーバの間の型
//!
//! ブラウザは文書そのもの（Automerge）も鍵も持たない。エンティティを受け取り、変えたエンティティを送る。
//! 一覧と意味は `docs/ja/develop/design/api/api.md`、仕組みは `docs/ja/develop/design/data/web-app.md`。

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
    ProjectId, RecurrenceRuleId, TagId, TaskId, TaskListId, UserId,
};
use flequit_model::types::project_types::MemberRole;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// 読み書きの単位
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum DocumentId {
    Project(ProjectId),
    /// 自分か、プロジェクトを共有している人のプロフィール
    Profile(UserId),
    /// 自分の個人設定
    Preferences(UserId),
}

/// 文書のある時点。ブラウザは中を見ず、同じかどうかを比べることと、書くときに添えることにだけ使う
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Hash, Default, Debug)]
#[serde(transparent)]
pub struct DocumentVersion(pub Vec<String>);

/// 読める文書の一覧
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Documents {
    pub documents: Vec<DocumentSummary>,
    /// サーバがまだ組み立てている文書がある。少し待って聞き直す
    pub is_preparing: bool,
    /// サーバが読めない文書がある。聞き直しても変わらない
    pub has_unreadable: bool,
    /// 承認された後にサーバがすること（`POST /v1/web/settle`）が残っている。頼むと、一覧が変わる
    #[serde(default)]
    pub is_unsettled: bool,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct DocumentSummary {
    pub document: DocumentId,
    pub version: DocumentVersion,
    /// 自分が所有するプロジェクトの置き場。招待コードに入れる
    #[serde(default)]
    pub space_id: Option<Uuid>,
}

/// 文書 1 つの中身
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Document {
    pub version: DocumentVersion,
    pub contents: Contents,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Contents {
    Project(Box<ProjectContents>),
    /// 鍵の一覧は除いてある
    Profile(Box<User>),
    Preferences(PreferencesContents),
}

/// プロジェクトにあるものすべて。削除済みのものも含む
///
/// タスクのタグと担当者は関連（`task_tags`・`task_assignments`）から読む。タスク自身の値は使わない。
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ProjectContents {
    pub project: Project,
    pub members: Vec<Member>,
    pub task_lists: Vec<TaskList>,
    pub tags: Vec<Tag>,
    pub tasks: Vec<Task>,
    pub recurrence_rules: Vec<RecurrenceRule>,
    pub task_tags: Vec<TaskTag>,
    pub task_assignments: Vec<TaskAssignment>,
    pub task_recurrences: Vec<TaskRecurrence>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PreferencesContents {
    pub tag_bookmarks: Vec<TagBookmark>,
    /// 参加を頼んだプロジェクト。取り下げたものと、退出したものは除く
    #[serde(default)]
    pub asked: Vec<AskedProject>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct AskedProject {
    pub project_id: ProjectId,
    /// まだ所有者の承認を待っている
    pub is_waiting: bool,
}

/// 参加の依頼。`display_name` のほかは、招待コードにあるもの
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct AskToJoin {
    pub space_id: Uuid,
    pub project_id: ProjectId,
    pub owner_id: UserId,
    /// 所有者の起点（16 進）
    pub owner_root: String,
    /// 所有者に見せる、自分の名前
    pub display_name: String,
}

/// 1 回の操作での変更。全部入るか、全部入らないか
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct WriteRequest {
    /// 操作ごとに新しく作る。応答が届かなかったら、同じ ID で同じ要求を送り直す
    pub id: Uuid,
    /// 同じ文書は 1 度だけ
    pub writes: Vec<DocumentWrite>,
}

/// 文書 1 つへの変更
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DocumentWrite {
    /// 変更の元にした版。サーバはここから枝分かれした変更として書く
    ///
    /// 新しいプロジェクトを作るときだけ空にする。`edits` は [`ProjectEdit::PutProject`] から始め、所有者は
    /// ログインしている人になる。
    pub base: DocumentVersion,
    #[serde(flatten)]
    pub edits: Edits,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Edits {
    Project {
        project_id: ProjectId,
        edits: Vec<ProjectEdit>,
    },
    /// 自分のプロフィール。鍵の一覧は変えられない
    Profile { user: Box<User> },
    /// 自分の個人設定
    Preferences { edits: Vec<PreferencesEdit> },
}

/// プロジェクトの中の変更 1 つ。`put_…` は、版の時点と違う項目だけを書く。ゴミ箱へ移すのは、`deleted` を立てた `put_…`
///
/// どれも、書いた人（`updated_by`）はログインしている人になる。
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "op", content = "value", rename_all = "snake_case")]
pub enum ProjectEdit {
    /// 基本情報。ID・所有者・作成日時は変えられない
    PutProject(Box<Project>),
    PutTaskList(Box<TaskList>),
    RemoveTaskList(TaskListId),
    PutTag(Box<Tag>),
    RemoveTag(TagId),
    PutTask(Box<Task>),
    RemoveTask(TaskId),
    PutRecurrenceRule(Box<RecurrenceRule>),
    RemoveRecurrenceRule(RecurrenceRuleId),
    PutTaskTag(Box<TaskTag>),
    RemoveTaskTag {
        task_id: TaskId,
        tag_id: TagId,
    },
    PutTaskAssignment(Box<TaskAssignment>),
    RemoveTaskAssignment {
        task_id: TaskId,
        user_id: UserId,
    },
    PutTaskRecurrence(Box<TaskRecurrence>),
    RemoveTaskRecurrence {
        task_id: TaskId,
    },
    /// メンバーを足すか、役割を変える。所有者だけができる
    PutMember {
        user_id: UserId,
        role: MemberRole,
        /// その人の起点（16 進）。足すときに要る。利用者が指紋を見比べた、[`JoinRequest::root`] を送る
        root: Option<String>,
    },
    /// メンバーを外す。所有者だけができる
    RemoveMember {
        user_id: UserId,
    },
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "op", content = "value", rename_all = "snake_case")]
pub enum PreferencesEdit {
    PutTagBookmark(Box<TagBookmark>),
    RemoveTagBookmark {
        project_id: ProjectId,
        tag_id: TagId,
    },
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Written {
    /// 書いた後の版。`writes` と同じ順
    ///
    /// ブラウザの見ていた版に、この変更だけを足した時点。続きの変更はここから書く。その間にほかの人が書いた分は
    /// 入っていないので、[`DocumentSummary::version`] と違えば取り直す。
    pub versions: Vec<DocumentVersion>,
}

/// 自分が所有するプロジェクトへの、参加の依頼
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Default, Debug)]
pub struct JoinRequests {
    pub requests: Vec<JoinRequest>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct JoinRequest {
    pub project_id: ProjectId,
    pub user_id: UserId,
    /// 起点（16 進）。指紋にして利用者が見比べる
    pub root: String,
    /// 名乗っているだけの名前
    pub display_name: String,
}

/// サーバが、利用者に代わって変更に署名する鍵
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct DelegatedKey {
    /// 公開鍵（16 進）。鍵の一覧に役割 `server` で載せる
    pub public_key: String,
    /// 一覧で認められている。それまでは書けない
    pub is_approved: bool,
}

/// Web で使うことの様子
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct WebAccess {
    /// サーバが代わりに署名する鍵。まだ作っていなければ無い
    pub key: Option<DelegatedKey>,
    /// 使えるが、端末鍵が無い。アプリを足すには復旧鍵が要る
    #[serde(default)]
    pub is_web_only: bool,
}

/// 承認を待っているブラウザ
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct WaitingBrowsers {
    pub browsers: Vec<WaitingBrowser>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct WaitingBrowser {
    pub id: Uuid,
    /// 名乗っているだけの名前
    pub name: String,
    /// そのブラウザの画面にも出ている値。利用者が見比べる
    pub confirmation_code: String,
    /// UNIX 時刻（ミリ秒）
    pub created_at: i64,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct ApproveBrowser {
    /// 利用者が見比べた値
    pub confirmation_code: String,
}

/// アカウントにログイン中の端末とブラウザ。最近使った順
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Logins {
    pub sessions: Vec<Login>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Login {
    pub id: Uuid,
    pub device_id: Uuid,
    pub device_name: String,
    /// 古いサーバは送らない
    #[serde(default)]
    pub is_browser: bool,
    /// UNIX 時刻（ミリ秒）
    pub last_used_at: i64,
    /// 要求した端末かブラウザ自身
    pub is_current: bool,
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use flequit_model::types::id_types::TagBookmarkId;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_write_reads_as_plain_json() {
        let (project, tag, user) = (ProjectId::new(), TagId::new(), UserId::new());
        let bookmark = TagBookmark {
            id: TagBookmarkId::new(),
            user_id: user,
            project_id: project,
            tag_id: tag,
            order_index: 3,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let request = WriteRequest {
            id: Uuid::nil(),
            writes: vec![
                DocumentWrite {
                    base: DocumentVersion(vec!["ab".into()]),
                    edits: Edits::Project {
                        project_id: project,
                        edits: vec![ProjectEdit::RemoveTag(tag)],
                    },
                },
                DocumentWrite {
                    base: DocumentVersion::default(),
                    edits: Edits::Preferences {
                        edits: vec![
                            PreferencesEdit::PutTagBookmark(Box::new(bookmark)),
                            PreferencesEdit::RemoveTagBookmark {
                                project_id: project,
                                tag_id: tag,
                            },
                        ],
                    },
                },
            ],
        };
        let sent = serde_json::to_value(&request).unwrap();
        assert_eq!(
            sent["writes"][0],
            json!({
                "base": ["ab"],
                "kind": "project",
                "project_id": project,
                "edits": [{ "op": "remove_tag", "value": tag }],
            })
        );
        let edits = &sent["writes"][1]["edits"];
        assert_eq!(edits[0]["value"]["order_index"], 3);
        assert_eq!(
            edits[1],
            json!({
                "op": "remove_tag_bookmark",
                "value": { "project_id": project, "tag_id": tag },
            })
        );
        let read: WriteRequest = serde_json::from_value(sent.clone()).unwrap();
        assert_eq!(serde_json::to_value(read).unwrap(), sent);
        assert_eq!(
            serde_json::to_value(DocumentId::Profile(user)).unwrap(),
            json!({ "kind": "profile", "id": user })
        );
    }
}
