//! タスク管理モデル
//!
//! このモジュールはタスクの基本構造とサブタスク付きタスクを定義します。
//!
//! ## 概要
//!
//! タスク管理では以下2つの主要構造体を提供：
//! - `Task`: 基本タスク情報（軽量、一般的な操作用）
//! - `TaskTree`: 子孫のタスクとタグ情報を含む完全なタスク構造
//!
//! ## 階層
//!
//! サブタスクは「親を持つタスク」で、深さに制限はない（`parent_task_id`）。
//! タスクリストへの所属は最上位のタスク（親なし）だけが持ち、子は `list_id = None` とする。
//! 最上位のタスクも `list_id = None` ならプロジェクト直下に置かれる。

use super::recurrence_rule::RecurrenceRule;
use crate::types::{
    id_types::{TagId, TaskId, TaskListId, UserId},
    task_types::TaskStatus,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use partially::Partial;
use serde::{Deserialize, Serialize};

use crate::models::ModelConverter;
use crate::traits::Trackable;
use crate::types::id_types::ProjectId;

/// 基本タスク情報を表現する構造体
///
/// タスクの核となる情報を管理します。Svelteフロントエンドとの互換性を重視し、
/// 柔軟な日時管理、優先度設定、チーム作業対応を実現します。
///
/// # フィールド
///
/// ## 基本情報
/// * `id` - タスクの一意識別子
/// * `project_id` - 所属プロジェクトID
/// * `list_id` - 所属タスクリストID（最上位のタスクだけ。`None` はプロジェクト直下）
/// * `parent_task_id` - 親タスクID（`None` は最上位のタスク）
/// * `title` - タスクタイトル（必須）
/// * `description` - タスクの詳細説明
///
/// ## 状態管理
/// * `status` - タスクステータス（TODO、進行中、完了等）
/// * `priority` - 優先度（数値、高いほど優先）
/// * `is_archived` - アーカイブ状態フラグ
/// * `order_index` - 表示順序（昇順ソート用）
///
/// ## 日時管理
/// * `start_date` - 開始日時（Optional）
/// * `end_date` - 終了日時（Optional）
/// * `is_range_date` - 期間指定フラグ（開始〜終了の期間タスク）
/// * `recurrence_rule` - 繰り返しルール（定期タスク用）
/// * `series_id` - 繰り返しの系列 ID（最初の回のタスク ID。`None` は自分が最初の回）
/// * `is_habit` - 「習慣」として記録するか
///
/// ## チーム機能
/// * `assigned_user_ids` - アサインされたユーザーIDリスト
/// * `tag_ids` - 付与されたタグIDリスト
///
/// ## システム情報
/// * `created_at` - タスク作成日時
/// * `updated_at` - 最終更新日時
///
/// # 設計思想
///
/// - **Svelte最適化**: フロントエンドでの表示・操作に最適化
/// - **軽量性**: 基本的な操作で頻繁に使用される軽量構造
/// - **チーム対応**: 複数ユーザーでの共同作業を前提とした設計
/// - **柔軟な日時**: 単発・期間・定期の多様な日時パターンに対応
///
/// # 使用場面
///
/// - タスクリスト表示
/// - 基本的なCRUD操作
/// - 検索・フィルタリング
/// - 軽量なデータ取得
#[derive(Debug, Clone, Serialize, Deserialize, Partial)]
#[partially(derive(Debug, Clone, Serialize, Deserialize, Default))]
pub struct Task {
    /// タスクの一意識別子
    pub id: TaskId,
    /// 所属プロジェクトID
    pub project_id: ProjectId,
    /// 所属タスクリストID
    ///
    /// 最上位のタスクだけが持つ。`None` はリストに属さずプロジェクト直下に置かれるタスクと、
    /// 子のタスク（位置は最上位の祖先から決まる）
    pub list_id: Option<TaskListId>,
    /// 親タスクID（`None` は最上位のタスク）
    #[serde(default)]
    pub parent_task_id: Option<TaskId>,
    /// タスクタイトル（必須）
    pub title: String,
    /// タスクの詳細説明
    pub description: Option<String>,
    /// タスクステータス（TODO、進行中、完了等）
    pub status: TaskStatus,
    /// 優先度（数値、高いほど優先）
    pub priority: i32,
    /// 予定開始日時（Optional）
    pub plan_start_date: Option<DateTime<Utc>>,
    /// 予定終了日時（Optional）
    pub plan_end_date: Option<DateTime<Utc>>,
    /// 実開始日時（Optional）
    pub do_start_date: Option<DateTime<Utc>>,
    /// 実終了日時（Optional）。完了にした時刻で、完了の取り消しで消える
    pub do_end_date: Option<DateTime<Utc>>,
    /// 繰り返しの系列 ID。系列の最初の回のタスク ID で、次の回へ引き継ぐ
    ///
    /// `None` は自分が最初の回。読むときは `series()` を使う
    #[serde(default)]
    pub series_id: Option<TaskId>,
    /// 「習慣」として記録するか（繰り返しタスクの設定。次の回へ引き継ぐ）
    #[serde(default)]
    pub is_habit: bool,
    /// 期間指定フラグ（開始〜終了の期間タスク）
    pub is_range_date: Option<bool>,
    /// 繰り返しルール（定期タスク用）
    pub recurrence_rule: Option<RecurrenceRule>,
    /// 通知する日時（UTC、任意数）
    #[serde(default)]
    pub reminders: Vec<DateTime<Utc>>,
    /// 表示順序（昇順ソート用）
    pub order_index: i32,
    /// アーカイブ状態フラグ
    pub is_archived: bool,
    /// アサインされたユーザーIDリスト
    pub assigned_user_ids: Vec<UserId>, // アサインされたユーザーIDの配列
    /// 付与されたタグIDリスト
    pub tag_ids: Vec<TagId>, // 付与されたタグIDの配列
    /// タスク作成日時
    pub created_at: DateTime<Utc>,
    /// 最終更新日時
    pub updated_at: DateTime<Utc>,
    /// 論理削除フラグ（Automerge同期用）
    pub deleted: bool,
    /// 最終更新者のユーザーID（必須、作成・更新・削除・復元すべての操作で記録）
    pub updated_by: UserId,
}

/// 子孫のタスクとタグ情報を含む完全なタスクツリー構造体
///
/// タスクの詳細表示や編集画面で使用される、関連データを含む完全な構造体です。
/// 子のタスクを `sub_tasks` に再帰的に持つため、任意の深さの階層を表せます。
///
/// # 基本フィールド
///
/// `Task`構造体と同様のフィールドに加えて、以下の関連データを含みます：
///
/// ## 関連データ
/// * `sub_tasks` - 子のタスクの配列（`TaskTree`、表示順序で並ぶ）
/// * `tags` - 付与されたタグの配列（Tag構造体の実体）
///
/// # 使用場面
///
/// - タスク詳細画面での表示
/// - タスク編集フォームでの初期データ
/// - サブタスク一覧を含む表示
/// - エクスポート機能での完全データ取得
///
/// # パフォーマンス考慮
///
/// 関連データを含むため、必要な場面でのみ使用することを推奨します。
/// 軽量な一覧表示等では`Task`構造体を使用してください。
///
/// # データ整合性
///
/// - `tag_ids`と`tags`の内容は一致する必要があります
/// - `sub_tasks`は`parent_task_id`がこのタスクを指すもののみ含まれます
///
/// # 使用例
///
/// ```rust,no_run
/// # use chrono::Utc;
/// # use flequit_model::models::task_projects::task::TaskTree;
/// # use flequit_model::types::id_types::{TaskId, TaskListId, UserId, ProjectId};
/// # use flequit_model::types::task_types::TaskStatus;
///
/// // タスク詳細画面での使用例
/// let detailed_task = TaskTree {
///     id: TaskId::new(),
///     project_id: ProjectId::new(),
///     list_id: Some(TaskListId::new()),
///     parent_task_id: None,
///     title: "新機能の実装".to_string(),
///     description: Some("ユーザー管理機能を実装".to_string()),
///     status: TaskStatus::InProgress,
///     priority: 5,
///     plan_start_date: Some(Utc::now()),
///     plan_end_date: None,
///     do_start_date: None,
///     do_end_date: None,
///     series_id: None,
///     is_habit: false,
///     is_range_date: Some(false),
///     recurrence_rule: None,
///     reminders: vec![],
///     assigned_user_ids: vec![],
///     order_index: 1,
///     is_archived: false,
///     created_at: Utc::now(),
///     updated_at: Utc::now(),
///     deleted: false,
///     updated_by: UserId::new(),
///     sub_tasks: vec![],
///     tag_ids: vec![],
/// };
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskTree {
    /// タスクの一意識別子
    pub id: TaskId,
    /// 所属プロジェクトID
    pub project_id: ProjectId,
    /// 所属タスクリストID（最上位のタスクだけ。`None` はプロジェクト直下）
    pub list_id: Option<TaskListId>,
    /// 親タスクID（`None` は最上位のタスク）
    #[serde(default)]
    pub parent_task_id: Option<TaskId>,
    /// タスクタイトル（必須）
    pub title: String,
    /// タスクの詳細説明
    pub description: Option<String>,
    /// タスクステータス（TODO、進行中、完了等）
    pub status: TaskStatus, // StringからTaskStatusに修正
    /// 優先度（数値、高いほど優先）
    pub priority: i32,
    /// 予定開始日時（Optional）
    pub plan_start_date: Option<DateTime<Utc>>,
    /// 予定終了日時（Optional）
    pub plan_end_date: Option<DateTime<Utc>>,
    /// 実開始日時（Optional）
    pub do_start_date: Option<DateTime<Utc>>,
    /// 実終了日時（Optional）。完了にした時刻で、完了の取り消しで消える
    pub do_end_date: Option<DateTime<Utc>>,
    /// 繰り返しの系列 ID。系列の最初の回のタスク ID で、次の回へ引き継ぐ
    ///
    /// `None` は自分が最初の回。読むときは `series()` を使う
    #[serde(default)]
    pub series_id: Option<TaskId>,
    /// 「習慣」として記録するか（繰り返しタスクの設定。次の回へ引き継ぐ）
    #[serde(default)]
    pub is_habit: bool,
    /// 期間指定フラグ（開始〜終了の期間タスク）
    pub is_range_date: Option<bool>, // 追加
    /// 繰り返しルール（定期タスク用）
    pub recurrence_rule: Option<RecurrenceRule>, // 追加
    /// 通知する日時（UTC、任意数）
    #[serde(default)]
    pub reminders: Vec<DateTime<Utc>>,
    /// アサインされたユーザーIDリスト
    pub assigned_user_ids: Vec<UserId>, // アサインされたユーザーIDの配列
    /// 表示順序（昇順ソート用）
    pub order_index: i32,
    /// アーカイブ状態フラグ
    pub is_archived: bool,
    /// タスク作成日時
    pub created_at: DateTime<Utc>,
    /// 最終更新日時
    pub updated_at: DateTime<Utc>,
    /// 論理削除フラグ（Automerge同期用）
    pub deleted: bool,
    /// 最終更新者のユーザーID（必須、作成・更新・削除・復元すべての操作で記録）
    pub updated_by: UserId,
    /// 子のタスク（表示順序で並ぶ）
    pub sub_tasks: Vec<TaskTree>,
    /// 付与されたタグIDの配列
    pub tag_ids: Vec<TagId>,
}

impl Task {
    /// 親を持たない（最上位の）タスクか
    pub fn is_root(&self) -> bool {
        self.parent_task_id.is_none()
    }

    /// 繰り返しの系列を見分ける ID（系列の最初の回のタスク ID）
    pub fn series(&self) -> TaskId {
        self.series_id.unwrap_or(self.id)
    }
}

impl TaskTree {
    /// 親を持たない（最上位の）タスクか
    pub fn is_root(&self) -> bool {
        self.parent_task_id.is_none()
    }

    /// 繰り返しの系列を見分ける ID（系列の最初の回のタスク ID）
    pub fn series(&self) -> TaskId {
        self.series_id.unwrap_or(self.id)
    }

    /// このタスクと子孫を行きがけ順（親 → 子を表示順）にたどる
    pub fn walk(&self) -> TaskTreeWalk<'_> {
        TaskTreeWalk { stack: vec![self] }
    }

    /// 子孫（自分を含まない）を行きがけ順にたどる
    pub fn descendants(&self) -> impl Iterator<Item = &TaskTree> {
        self.walk().skip(1)
    }

    /// このタスクか子孫のうち `id` のもの
    pub fn find(&self, id: &TaskId) -> Option<&TaskTree> {
        self.walk().find(|task| task.id == *id)
    }

    /// このタスクか子孫のうち `id` のもの（書き換え用）
    pub fn find_mut(&mut self, id: &TaskId) -> Option<&mut TaskTree> {
        if self.id == *id {
            return Some(self);
        }
        self.sub_tasks
            .iter_mut()
            .find_map(|child| child.find_mut(id))
    }

    /// `id` のタスクまでの道筋（自分から `id` の親まで）。見つからなければ `None`
    pub fn path_to(&self, id: &TaskId) -> Option<Vec<&TaskTree>> {
        if self.id == *id {
            return Some(Vec::new());
        }
        self.sub_tasks.iter().find_map(|child| {
            child.path_to(id).map(|mut path| {
                path.insert(0, self);
                path
            })
        })
    }
}

/// [`TaskTree::walk`] の反復子
pub struct TaskTreeWalk<'a> {
    stack: Vec<&'a TaskTree>,
}

impl<'a> Iterator for TaskTreeWalk<'a> {
    type Item = &'a TaskTree;

    fn next(&mut self) -> Option<Self::Item> {
        let task = self.stack.pop()?;
        self.stack.extend(task.sub_tasks.iter().rev());
        Some(task)
    }
}

#[async_trait]
impl ModelConverter<Task> for TaskTree {
    async fn to_model(&self) -> Result<Task, String> {
        // TaskTreeからTaskに変換（関連データのsub_tasks, tag_idsは直接使用）
        Ok(Task {
            id: self.id,
            project_id: self.project_id,
            list_id: self.list_id,
            parent_task_id: self.parent_task_id,
            title: self.title.clone(),
            description: self.description.clone(),
            status: self.status.clone(),
            priority: self.priority,
            plan_start_date: self.plan_start_date,
            plan_end_date: self.plan_end_date,
            do_start_date: self.do_start_date,
            do_end_date: self.do_end_date,
            series_id: self.series_id,
            is_habit: self.is_habit,
            is_range_date: self.is_range_date,
            recurrence_rule: self.recurrence_rule.clone(),
            reminders: self.reminders.clone(),
            assigned_user_ids: self.assigned_user_ids.clone(),
            tag_ids: self.tag_ids.clone(), // タグIDリストをそのまま使用
            order_index: self.order_index,
            is_archived: self.is_archived,
            created_at: self.created_at,
            updated_at: self.updated_at,
            deleted: self.deleted,
            updated_by: self.updated_by,
        })
    }
}

impl Trackable for Task {
    fn mark_created(&mut self, user_id: UserId, timestamp: DateTime<Utc>) {
        self.created_at = timestamp;
        self.updated_at = timestamp;
        self.updated_by = user_id;
        self.deleted = false;
    }

    fn mark_updated(&mut self, user_id: UserId, timestamp: DateTime<Utc>) {
        self.updated_at = timestamp;
        self.updated_by = user_id;
    }

    fn mark_deleted(&mut self, user_id: UserId, timestamp: DateTime<Utc>) {
        self.deleted = true;
        self.updated_at = timestamp;
        self.updated_by = user_id;
    }

    fn mark_restored(&mut self, user_id: UserId, timestamp: DateTime<Utc>) {
        self.deleted = false;
        self.updated_at = timestamp;
        self.updated_by = user_id;
    }

    fn is_deleted(&self) -> bool {
        self.deleted
    }

    fn get_updated_by(&self) -> UserId {
        self.updated_by
    }

    fn get_created_at(&self) -> DateTime<Utc> {
        self.created_at
    }

    fn get_updated_at(&self) -> DateTime<Utc> {
        self.updated_at
    }
}

impl Trackable for TaskTree {
    fn mark_created(&mut self, user_id: UserId, timestamp: DateTime<Utc>) {
        self.created_at = timestamp;
        self.updated_at = timestamp;
        self.updated_by = user_id;
        self.deleted = false;
    }

    fn mark_updated(&mut self, user_id: UserId, timestamp: DateTime<Utc>) {
        self.updated_at = timestamp;
        self.updated_by = user_id;
    }

    fn mark_deleted(&mut self, user_id: UserId, timestamp: DateTime<Utc>) {
        self.deleted = true;
        self.updated_at = timestamp;
        self.updated_by = user_id;
    }

    fn mark_restored(&mut self, user_id: UserId, timestamp: DateTime<Utc>) {
        self.deleted = false;
        self.updated_at = timestamp;
        self.updated_by = user_id;
    }

    fn is_deleted(&self) -> bool {
        self.deleted
    }

    fn get_updated_by(&self) -> UserId {
        self.updated_by
    }

    fn get_created_at(&self) -> DateTime<Utc> {
        self.created_at
    }

    fn get_updated_at(&self) -> DateTime<Utc> {
        self.updated_at
    }
}
