use flequit_model::types::id_types::{ProjectId, UserId};
use serde::{Deserialize, Serialize};

/// Automerge ドキュメントの種類
///
/// 設計: `docs/ja/develop/design/data/automerge-repo-dataflow.md` §2
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DocumentType {
    /// 設定・プロジェクト一覧ドキュメント (settings.automerge)
    /// - プロジェクト一覧
    /// - アプリケーション設定
    /// - UI設定項目
    Settings,

    /// アカウント情報ドキュメント (account.automerge)
    /// - 認証情報
    /// - アカウント設定
    Account,

    /// ②（公開用ユーザーアカウント）のプロフィール (profile_{user_id}.automerge)
    ///
    /// 共有相手に見える。プロジェクトを共有する相手と同期する。後で鍵の一覧も入れる
    Profile(UserId),

    /// ②の個人設定 (preferences_{user_id}.automerge)
    ///
    /// ピン留めしたタグなど。その②の端末どうしでだけ同期し、共有相手には渡さない
    Preferences(UserId),

    /// 以前の、全員のプロフィールと個人設定を 1 つにまとめていた文書 (user.automerge)
    ///
    /// 起動時に [`DocumentType::Profile`] と [`DocumentType::Preferences`] へ移してから
    /// `.deleted/` へ移す。読むのはその移し替えだけ
    LegacyUser,

    /// プロジェクト別ドキュメント (project_{project_id}.automerge)
    /// - プロジェクト詳細
    /// - タスクリスト、タスク、サブタスク
    /// - タグ、メンバー
    Project(ProjectId), // project_id
}

const PROFILE_PREFIX: &str = "profile_";
const PREFERENCES_PREFIX: &str = "preferences_";

/// `{prefix}{uuid}.automerge` から `UserId` を取り出す
fn parse_user_id(filename: &str, prefix: &str) -> Option<UserId> {
    let id = filename.strip_prefix(prefix)?.strip_suffix(".automerge")?;
    UserId::try_from_str(id).ok()
}

impl DocumentType {
    /// ファイル名を生成
    pub fn filename(&self) -> String {
        match self {
            DocumentType::Settings => "settings.automerge".to_string(),
            DocumentType::Account => "account.automerge".to_string(),
            DocumentType::Profile(id) => format!("{PROFILE_PREFIX}{id}.automerge"),
            DocumentType::Preferences(id) => format!("{PREFERENCES_PREFIX}{id}.automerge"),
            DocumentType::LegacyUser => "user.automerge".to_string(),
            DocumentType::Project(id) => format!("project_{}.automerge", id),
        }
    }

    /// プロジェクトIDを取得（Project型の場合のみ）
    pub fn project_id(&self) -> Option<ProjectId> {
        match self {
            DocumentType::Project(id) => Some(*id),
            _ => None,
        }
    }

    /// ファイル名からDocumentTypeを判定
    pub fn from_filename(filename: &str) -> Option<Self> {
        match filename {
            "settings.automerge" => Some(DocumentType::Settings),
            "account.automerge" => Some(DocumentType::Account),
            "user.automerge" => Some(DocumentType::LegacyUser),
            name if name.starts_with(PROFILE_PREFIX) => {
                parse_user_id(name, PROFILE_PREFIX).map(DocumentType::Profile)
            }
            name if name.starts_with(PREFERENCES_PREFIX) => {
                parse_user_id(name, PREFERENCES_PREFIX).map(DocumentType::Preferences)
            }
            name if name.starts_with("project_") && name.ends_with(".automerge") => {
                // "project_{uuid}.automerge" から uuid を抽出
                let id_str = name.strip_prefix("project_")?.strip_suffix(".automerge")?;
                let uuid = uuid::Uuid::parse_str(id_str).ok()?;
                let project_id = ProjectId::from(uuid);
                Some(DocumentType::Project(project_id))
            }
            _ => None,
        }
    }
}
