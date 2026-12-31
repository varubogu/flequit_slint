use thiserror::Error;

/// 署名の記録・鍵の一覧の読み書きで起きる失敗
#[derive(Debug, Error)]
pub enum SignatureError {
    /// 記録や項目の形が正しくない（読めない行、長さの違う値など）
    #[error("malformed signature data: {0}")]
    Malformed(String),
    /// ファイルの読み書きに失敗した
    #[error("signature log I/O failed: {0}")]
    Io(#[from] std::io::Error),
    /// 自分の記録のファイルが壊れていて、続きを書けない
    #[error("signature log is broken and cannot be extended: {0}")]
    BrokenLog(String),
}
