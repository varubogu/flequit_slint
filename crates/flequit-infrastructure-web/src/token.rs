//! アクセストークン

use std::sync::{Arc, Mutex, PoisonError};

/// アクセストークン。メモリにだけ持つ。ログインの側が、期限の前に入れ替える
#[derive(Clone, Default)]
pub struct AccessToken(Arc<Mutex<String>>);

impl AccessToken {
    pub fn new(token: impl Into<String>) -> Self {
        Self(Arc::new(Mutex::new(token.into())))
    }

    pub fn set(&self, token: impl Into<String>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = token.into();
    }

    /// `Authorization` に入れる値
    pub fn header(&self) -> String {
        let token = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        format!("Bearer {token}")
    }
}

/// 中身を記録に残さない
impl std::fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccessToken")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_is_not_printed() {
        assert!(!format!("{:?}", AccessToken::new("secret")).contains("secret"));
    }
}
