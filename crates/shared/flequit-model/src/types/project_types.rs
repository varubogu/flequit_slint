//! プロジェクト管理に関連する型を定義します。
use serde::{Deserialize, Serialize};

/// プロジェクトの状態を示します。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ProjectStatus {
    /// 計画中
    Planning,
    /// 進行中
    Active,
    /// 保留中
    OnHold,
    /// 完了
    Completed,
}

/// プロジェクトメンバーの役割
///
/// 何ができるかは `docs/ja/develop/design/data/data-security.md` の権限マトリックスに従う。
/// 保存するときの名前は [`MemberRole::as_str`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MemberRole {
    /// 所有者: プロジェクトの削除、メンバーの招待・除名・役割の変更を含む全権限
    Owner,
    /// 編集者: タスクの作成・編集・削除、コメント
    Editor,
    /// 閲覧者: 読み取りとエクスポートだけ
    Viewer,
    /// コメンター: 読み取りとコメント
    Commenter,
}

impl MemberRole {
    /// 保存するときの名前
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Editor => "editor",
            Self::Viewer => "viewer",
            Self::Commenter => "commenter",
        }
    }

    /// 保存した名前から読む
    ///
    /// 役割の名前を設計書に揃える前の `admin` と `member` は、タスクを編集できた役割なので編集者として読む。
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "owner" => Some(Self::Owner),
            "editor" | "admin" | "member" => Some(Self::Editor),
            "viewer" => Some(Self::Viewer),
            "commenter" => Some(Self::Commenter),
            _ => None,
        }
    }

    /// プロジェクトの削除と、メンバーの招待・除名・役割の変更
    pub fn can_manage_members(self) -> bool {
        matches!(self, Self::Owner)
    }

    /// タスクの作成・編集・削除
    pub fn can_edit_tasks(self) -> bool {
        matches!(self, Self::Owner | Self::Editor)
    }

    /// コメントの投稿とファイルの添付
    pub fn can_comment(self) -> bool {
        matches!(self, Self::Owner | Self::Editor | Self::Commenter)
    }

    /// エクスポート
    pub fn can_export(self) -> bool {
        matches!(self, Self::Owner | Self::Editor | Self::Viewer)
    }
}

#[cfg(test)]
mod member_role_tests {
    use super::MemberRole;

    #[test]
    fn roles_round_trip_through_their_stored_names() {
        for role in [
            MemberRole::Owner,
            MemberRole::Editor,
            MemberRole::Viewer,
            MemberRole::Commenter,
        ] {
            assert_eq!(MemberRole::parse(role.as_str()), Some(role));
        }
        assert_eq!(MemberRole::parse("unknown"), None);
    }

    #[test]
    fn the_old_role_names_read_as_editor() {
        assert_eq!(MemberRole::parse("admin"), Some(MemberRole::Editor));
        assert_eq!(MemberRole::parse("member"), Some(MemberRole::Editor));
    }

    #[test]
    fn the_permissions_follow_the_matrix() {
        use MemberRole::*;
        assert!(Owner.can_manage_members() && !Editor.can_manage_members());
        assert!(Editor.can_edit_tasks() && !Viewer.can_edit_tasks() && !Commenter.can_edit_tasks());
        assert!(Commenter.can_comment() && !Viewer.can_comment());
        assert!(Viewer.can_export() && !Commenter.can_export());
    }
}
