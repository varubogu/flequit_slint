//! ②の結び付け: サーバのアカウントに、鍵を持つ端末が②を結び付けるための署名

use flequit_infrastructure_automerge::signatures::{PublicKey, SecretKey};

use crate::Principal;

const DOMAIN: &[u8] = b"flequit/server-link/v1\0";

/// 端末鍵を持っていることの証明
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LinkProof {
    pub principal: Principal,
    pub public_key: PublicKey,
    pub sig: [u8; 64],
}

impl LinkProof {
    /// サーバ `server`（公開 URL）が出した一度きりの値 `nonce` に署名する。
    /// URL を含めるので、別のサーバが取り次いでも使えない
    pub fn sign(secret: &SecretKey, server: &str, nonce: &[u8; 32], principal: Principal) -> Self {
        let public_key = secret.public_key();
        Self {
            sig: secret.sign(&signed_bytes(&public_key, server, nonce, &principal)),
            principal,
            public_key,
        }
    }

    pub fn verify(&self, server: &str, nonce: &[u8; 32]) -> bool {
        self.public_key.verify(
            &signed_bytes(&self.public_key, server, nonce, &self.principal),
            &self.sig,
        )
    }
}

fn signed_bytes(key: &PublicKey, server: &str, nonce: &[u8; 32], principal: &Principal) -> Vec<u8> {
    // 末尾の `/` の有無で食い違わないようにする
    let server = server.trim_end_matches('/').as_bytes();
    let mut bytes = DOMAIN.to_vec();
    bytes.extend_from_slice(&(server.len() as u32).to_be_bytes());
    bytes.extend_from_slice(server);
    bytes.extend_from_slice(nonce);
    bytes.extend_from_slice(principal.user.0.as_bytes());
    bytes.extend_from_slice(&principal.root.0);
    bytes.extend_from_slice(key.as_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use flequit_model::types::id_types::UserId;

    use super::*;

    #[test]
    fn a_proof_holds_for_one_server_one_nonce_and_one_person() {
        let device = SecretKey::generate();
        let person = |user| Principal {
            user,
            root: SecretKey::generate().key_id(),
        };
        let proof = LinkProof::sign(
            &device,
            "https://sync.example",
            &[1; 32],
            person(UserId::new()),
        );
        assert!(proof.verify("https://sync.example/", &[1; 32]));
        assert!(!proof.verify("https://evil.example", &[1; 32]));
        assert!(!proof.verify("https://sync.example", &[2; 32]));
        let other_person = LinkProof {
            principal: person(proof.principal.user),
            ..proof.clone()
        };
        assert!(!other_person.verify("https://sync.example", &[1; 32]));
        let other_key = LinkProof {
            public_key: SecretKey::generate().public_key(),
            ..proof
        };
        assert!(!other_key.verify("https://sync.example", &[1; 32]));
    }
}
