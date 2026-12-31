//! サーバの HTTP の応答の読み方

use serde::Deserialize;

use crate::transport::TransportError;

/// 更新の合図の行（`docs/ja/develop/design/data/server-events.md`）
const CHANGED: &str = "event: changed";

/// 長すぎる行は合図ではない。ためずに捨てる
const LONGEST_LINE: usize = 1024;

#[derive(Deserialize)]
struct Failure {
    error: FailureDetail,
}

#[derive(Deserialize)]
struct FailureDetail {
    code: String,
    message: String,
}

pub fn unavailable(why: impl Into<String>) -> TransportError {
    TransportError::Unavailable(why.into())
}

/// 成功でない応答の意味
pub fn failure(status: u16, text: &str) -> TransportError {
    let detail = serde_json::from_str::<Failure>(text).ok();
    let (code, message) = match detail {
        Some(Failure { error }) => (error.code, error.message),
        None => (String::new(), format!("status {status}")),
    };
    match (status, &*code) {
        (401, _) => TransportError::LoginRequired,
        (_, "AUTH_004") => TransportError::NotApproved,
        (_, "SYNC_009") => TransportError::Full,
        // 中継の `404` は、サーバに無いことを意味しない
        (404, "GENERAL_003") => TransportError::NotFound,
        (400..500, code) if !code.is_empty() && status != 429 => TransportError::Refused(message),
        (413, _) => TransportError::Refused(message),
        _ => unavailable(message),
    }
}

/// 途切れて届くものを、行に戻す
#[derive(Debug, Default)]
pub struct Lines(Vec<u8>);

impl Lines {
    /// `bytes` で終わった行のうち、合図の数
    pub fn push(&mut self, bytes: &[u8]) -> usize {
        let mut signals = 0;
        for byte in bytes {
            if *byte == b'\n' {
                signals += usize::from(self.0 == CHANGED.as_bytes());
                self.0.clear();
            } else if self.0.len() < LONGEST_LINE {
                self.0.push(*byte);
            }
        }
        signals
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_come_out_of_any_split() {
        let sent = b": \n\nevent: changed\ndata:\n\nevent: changed\ndata:\n\n";
        for size in 1..sent.len() {
            let mut lines = Lines::default();
            let signals: usize = sent.chunks(size).map(|part| lines.push(part)).sum();
            assert_eq!(signals, 2, "in parts of {size}");
        }
    }

    #[test]
    fn only_the_server_itself_turns_a_request_down() {
        let said = |code: &str| {
            serde_json::json!({ "status": "error", "error": { "code": code, "message": "no" } })
                .to_string()
        };
        let refused = TransportError::Refused("no".into());
        assert_eq!(failure(409, &said("SYNC_010")), refused);
        assert_eq!(failure(403, &said("SYNC_004")), refused);
        assert_eq!(failure(403, &said("SYNC_009")), TransportError::Full);
        assert_eq!(failure(404, &said("GENERAL_003")), TransportError::NotFound);
        assert_eq!(failure(403, &said("AUTH_004")), TransportError::NotApproved);
        assert_eq!(
            failure(401, &said("AUTH_002")),
            TransportError::LoginRequired
        );
        let tries_again = [
            failure(429, &said("GENERAL_005")),
            failure(500, &said("GENERAL_001")),
            failure(502, "<html>"),
            failure(404, "<html>"),
        ];
        for error in tries_again {
            assert!(matches!(error, TransportError::Unavailable(_)), "{error:?}");
        }
    }
}
