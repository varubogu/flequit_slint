//! アクセストークン（JWT）
//!
//! 自分で発行して自分で確かめるだけなので、方式は Ed25519（`EdDSA`）の 1 つに固定する。
//! トークンの側が名乗る方式は選択に使わず、ヘッダーが 1 文字でも違えば受け付けない。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_infrastructure_automerge::signatures::SecretKey;
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use super::error::ApiError;
use crate::store::Session;

/// 正しいアクセストークンが示すもの
#[derive(PartialEq, Eq, Debug)]
pub struct Access {
    pub session: Uuid,
    /// 期限までの残り
    pub lifetime: Duration,
}

/// 有効期間（秒）
pub const LIFETIME: u64 = 15 * 60;

const HEADER: &str = r#"{"alg":"EdDSA","typ":"JWT"}"#;

pub struct AccessTokens {
    key: SecretKey,
    audience: String,
}

#[derive(Serialize, Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    /// ②の `UserId`。まだ結び付けていなければ無い
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sub: Option<String>,
    sid: Uuid,
    iat: u64,
    exp: u64,
}

impl AccessTokens {
    pub fn new(key: SecretKey, public_url: &Url) -> Self {
        Self {
            key,
            audience: public_url.as_str().trim_end_matches('/').to_string(),
        }
    }

    pub fn issue(&self, session: &Session) -> String {
        self.issue_at(session, now())
    }

    fn issue_at(&self, session: &Session, now: u64) -> String {
        let claims = Claims {
            iss: self.audience.clone(),
            aud: self.audience.clone(),
            sub: session.principal.map(|principal| principal.user.as_str()),
            sid: session.id,
            iat: now,
            exp: now + LIFETIME,
        };
        let claims = serde_json::to_vec(&claims).expect("claims always serialize");
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(HEADER),
            URL_SAFE_NO_PAD.encode(claims)
        );
        let sig = URL_SAFE_NO_PAD.encode(self.key.sign(signed.as_bytes()));
        format!("{signed}.{sig}")
    }

    /// 正しければ、だれのものかを返す。そのセッションが続いているかは、呼び出した側が確かめる
    pub fn verify(&self, token: &str) -> Result<Access, ApiError> {
        let (signed, sig) = token.rsplit_once('.').ok_or_else(ApiError::unauthorized)?;
        let (header, claims) = signed.split_once('.').ok_or_else(ApiError::unauthorized)?;
        let sig: [u8; 64] = URL_SAFE_NO_PAD
            .decode(sig)
            .ok()
            .and_then(|sig| sig.try_into().ok())
            .ok_or_else(ApiError::unauthorized)?;
        if header != URL_SAFE_NO_PAD.encode(HEADER)
            || !self.key.public_key().verify(signed.as_bytes(), &sig)
        {
            return Err(ApiError::unauthorized());
        }
        let claims: Claims = URL_SAFE_NO_PAD
            .decode(claims)
            .ok()
            .and_then(|claims| serde_json::from_slice(&claims).ok())
            .ok_or_else(ApiError::unauthorized)?;
        if claims.aud != self.audience || claims.iss != self.audience {
            return Err(ApiError::unauthorized());
        }
        let lifetime = claims.exp.saturating_sub(now());
        if lifetime == 0 {
            return Err(ApiError::expired());
        }
        Ok(Access {
            session: claims.sid,
            lifetime: Duration::from_secs(lifetime),
        })
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(key: &SecretKey, url: &str) -> AccessTokens {
        AccessTokens::new(
            SecretKey::from_bytes(&key.to_bytes()),
            &Url::parse(url).unwrap(),
        )
    }

    #[test]
    fn a_token_is_good_here_and_now_only() {
        let key = SecretKey::generate();
        let here = tokens(&key, "https://sync.example");
        let session = Session {
            id: Uuid::new_v4(),
            account: Uuid::new_v4(),
            device_id: Uuid::new_v4(),
            principal: None,
            device_key: None,
            is_browser: false,
            is_approved: false,
        };
        let token = here.issue(&session);
        assert_eq!(here.verify(&token).unwrap().session, session.id);

        let old = here.issue_at(&session, now() - LIFETIME);
        assert!(here.verify(&old).is_err());
        assert!(
            tokens(&key, "https://other.example")
                .verify(&token)
                .is_err()
        );
        assert!(
            tokens(&SecretKey::generate(), "https://sync.example")
                .verify(&token)
                .is_err()
        );
        // 署名の無いトークン
        let (signed, _) = token.rsplit_once('.').unwrap();
        let claims = signed.split_once('.').unwrap().1;
        let none = URL_SAFE_NO_PAD.encode(r#"{"alg":"none","typ":"JWT"}"#);
        for forged in [
            format!("{none}.{claims}."),
            format!("{signed}."),
            String::new(),
        ] {
            assert!(here.verify(&forged).is_err(), "{forged}");
        }
    }
}
