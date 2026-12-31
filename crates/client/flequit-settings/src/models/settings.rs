//! アプリケーション設定構造体
//!
//! このモジュールはアプリケーションの全設定項目を管理する構造体を定義します。

use partially::Partial;
use serde::{Deserialize, Serialize};

use super::calendar_feed::CalendarFeed;
use super::custom_due_filter::CustomDueFilter;
use super::datetime_format::DateTimeFormat;
use super::due_date_buttons::DueDateButtons;
use super::recurrence_preset::RecurrencePreset;
use super::reminder_preset::{ReminderPreset, default_reminder_presets};
use super::time_label::TimeLabel;
use super::view_item::ViewItem;

/// アプリケーション設定構造体（フラット構造）
///
/// アプリケーションの全設定項目を単一の構造体で管理します。
/// フロントエンドのSettings型に対応しています。
/// 設定ファイルは旧 Tauri 版と同じ `settings.yml` を共有するため、
/// キーは旧実装と同じ camelCase で読み書きし、snake_case も alias で受け付ける。
#[derive(Debug, Clone, Serialize, Deserialize, Partial)]
#[serde(rename_all = "camelCase")]
#[partially(derive(Debug, Clone, Serialize, Deserialize, Default))]
pub struct Settings {
    // テーマ・外観設定
    /// UIテーマ（"system", "light", "dark"）
    pub theme: String,
    /// 言語設定（ISO 639-1形式）
    pub language: String,
    /// フォント名
    pub font: String,
    /// フォントサイズ
    #[serde(alias = "font_size")]
    pub font_size: i32,
    /// フォント色
    #[serde(alias = "font_color")]
    pub font_color: String,
    /// 背景色
    #[serde(alias = "background_color")]
    pub background_color: String,

    // 基本設定
    /// 週の開始曜日（"sunday", "monday"）
    #[serde(alias = "week_start")]
    pub week_start: String,
    /// Enables Vim-style task-list navigation (j/k and g/G).
    #[serde(default, alias = "vim_mode")]
    pub vim_mode: bool,
    /// タスク詳細のタグ入力欄に表示するサジェストの件数
    ///
    /// 項目が無い旧ファイルでは 0 になり、UI 側で既定値（5件）として扱う。
    #[serde(default, alias = "tag_suggestion_count")]
    pub tag_suggestion_count: i32,
    /// カレンダー・ガントのドラッグで開始・期限を変える刻み（分）
    ///
    /// 項目が無い旧ファイルでは 0 になり、UI 側で既定値（15分）として扱う。
    #[serde(default, alias = "schedule_snap_minutes")]
    pub schedule_snap_minutes: i32,
    /// タイムゾーン
    pub timezone: String,
    /// カスタム期限フィルタ（値と単位。旧形式の日数配列も読み込める）
    #[serde(
        default,
        alias = "custom_due_filters",
        alias = "customDueDays",
        alias = "custom_due_days"
    )]
    pub custom_due_filters: Vec<CustomDueFilter>,
    /// 繰り返し設定のカスタム項目
    #[serde(default, alias = "custom_recurrence_presets")]
    pub custom_recurrence_presets: Vec<RecurrencePreset>,
    /// リマインダー追加時に表示する相対時間の候補
    #[serde(default = "missing_reminder_presets", alias = "reminder_presets")]
    pub reminder_presets: Vec<ReminderPreset>,
    /// 選択した日時フォーマット
    #[serde(alias = "datetime_format")]
    pub datetime_format: DateTimeFormat,
    /// 日時フォーマット一覧
    #[serde(alias = "datetime_formats")]
    pub datetime_formats: Vec<DateTimeFormat>,
    /// 時刻ラベル
    #[serde(alias = "time_labels")]
    pub time_labels: Vec<TimeLabel>,

    // 表示設定
    /// 期日ボタンの表示設定
    #[serde(alias = "due_date_buttons")]
    pub due_date_buttons: Vec<DueDateButtons>,
    /// ビューアイテム設定
    #[serde(alias = "view_items")]
    pub view_items: Vec<ViewItem>,
    /// タスク一覧の表示方法（"list", "grid", "kanban", "calendar", "gantt", "habit"）
    ///
    /// 項目が無い旧ファイルでは空文字になり、UI 側でリストとして扱う。
    #[serde(default, alias = "task_view")]
    pub task_view: String,

    // 検索
    /// 検索ボックスの内部クエリ（起動時に復元する。言語に依存しない形式）
    #[serde(default, alias = "search_query")]
    pub search_query: String,
    /// 最近タスクを追加したタスクリストの ID（新しい順）
    #[serde(default, alias = "recent_task_destinations")]
    pub recent_task_destinations: Vec<String>,

    /// 同期フォルダとの同期を「手動」にしたプロジェクトの ID。それ以外は即時
    /// （`docs/ja/develop/design/data/folder-sync.md`）
    #[serde(default, alias = "manual_sync_projects")]
    pub manual_sync_projects: Vec<String>,
    /// 他の人と共有しているプロジェクトの共有フォルダ（プロジェクト ID → フォルダ）。端末ごと
    #[serde(default, alias = "shared_project_folders")]
    pub shared_project_folders: std::collections::BTreeMap<String, String>,
    /// 外部カレンダー用の `.ics` の書き出し。端末ごと
    #[serde(default, alias = "calendar_feeds")]
    pub calendar_feeds: Vec<CalendarFeed>,
    /// アプリロック。起動時と、しばらく離れて戻ったときに OS の認証を求める。端末ごと
    #[serde(default, alias = "app_lock")]
    pub app_lock: bool,
}

// `partially` forwards serde attributes to Option-wrapped fields. A missing
// full setting needs the legacy choices; a missing partial update must do nothing.
trait MissingReminderPresets {
    fn missing() -> Self;
}

impl MissingReminderPresets for Vec<ReminderPreset> {
    fn missing() -> Self {
        default_reminder_presets()
    }
}

impl MissingReminderPresets for Option<Vec<ReminderPreset>> {
    fn missing() -> Self {
        None
    }
}

fn missing_reminder_presets<T: MissingReminderPresets>() -> T {
    T::missing()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            language: "ja".to_string(),
            font: "system".to_string(),
            font_size: 13,
            font_color: "#000000".to_string(),
            background_color: "#FFFFFF".to_string(),
            week_start: "sunday".to_string(),
            vim_mode: false,
            tag_suggestion_count: 5,
            schedule_snap_minutes: 15,
            timezone: "Asia/Tokyo".to_string(),
            custom_due_filters: vec![],
            custom_recurrence_presets: vec![],
            reminder_presets: default_reminder_presets(),
            datetime_format: DateTimeFormat::default(),
            datetime_formats: vec![],
            time_labels: vec![],
            due_date_buttons: vec![
                DueDateButtons::new("overdue".into(), "overdue".into(), false, 0),
                DueDateButtons::new("today".into(), "today".into(), true, 1),
                DueDateButtons::new("tomorrow".into(), "tomorrow".into(), true, 2),
                DueDateButtons::new("three-days".into(), "three-days".into(), false, 3),
                DueDateButtons::new("this-week".into(), "this-week".into(), true, 4),
                DueDateButtons::new("this-month".into(), "this-month".into(), false, 5),
                DueDateButtons::new("this-quarter".into(), "this-quarter".into(), false, 6),
                DueDateButtons::new("this-year".into(), "this-year".into(), false, 7),
                DueDateButtons::new(
                    "this-fiscal-year".into(),
                    "this-fiscal-year".into(),
                    false,
                    8,
                ),
            ],
            view_items: vec![],
            task_view: "list".to_string(),
            search_query: String::new(),
            recent_task_destinations: vec![],
            manual_sync_projects: vec![],
            shared_project_folders: Default::default(),
            calendar_feeds: vec![],
            app_lock: false,
        }
    }
}
