//! パスキー（WebAuthn）の応答を確かめる
//!
//! 端末の製造元の証明（attestation）は求めない。登録のときに届くものはどれも署名されていないので、公開鍵は
//! ブラウザが取り出した形（SubjectPublicKeyInfo）で受け取る。確かめるのは、このサーバの画面で、出した値に対して、
//! 本人確認をして作ったことと、ログインのときの署名。署名の計算は `ring` に任せる。

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ED25519, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey,
    VerificationAlgorithm,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;
use url::{Host, Url};

/// 受け付ける署名の方式（COSE の番号）。上から順に望ましい
pub const ALGORITHMS: [i32; 3] = [ES256, ED_DSA, RS256];
const ES256: i32 = -7;
const ED_DSA: i32 = -8;
/// Windows Hello の古い端末が使う
const RS256: i32 = -257;

const MAX_CREDENTIAL_ID: usize = 1023;
const MAX_PUBLIC_KEY: usize = 2048;

/// 本人が操作した
const USER_PRESENT: u8 = 0x01;
/// 指紋や PIN で本人を確かめた
const USER_VERIFIED: u8 = 0x04;
const BACKUP_ELIGIBLE: u8 = 0x08;
const BACKED_UP: u8 = 0x10;
const HAS_CREDENTIAL: u8 = 0x40;

#[derive(Debug, Error, PartialEq, Eq)]
#[error("not a valid passkey response: {0}")]
pub struct PasskeyError(&'static str);

fn unless(is_right: bool, problem: &'static str) -> Result<(), PasskeyError> {
    if is_right {
        Ok(())
    } else {
        Err(PasskeyError(problem))
    }
}

/// ブラウザの応答。`passkey.js` が送る形で、バイト列はどれも base64url
#[derive(Deserialize)]
pub struct Registration {
    id: String,
    client_data: String,
    authenticator_data: String,
    public_key: String,
}

#[derive(Deserialize)]
pub struct Login {
    id: String,
    client_data: String,
    authenticator_data: String,
    signature: String,
    #[serde(default)]
    pub user_handle: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(default)]
    cross_origin: bool,
}

/// 登録するパスキー
#[derive(Debug, PartialEq, Eq)]
pub struct NewPasskey {
    pub credential_id: Vec<u8>,
    pub public_key: Vec<u8>,
    pub counter: u32,
}

/// パスキーが結び付くサーバ
#[derive(Clone, Debug)]
pub struct RelyingParty {
    pub id: String,
    origin: String,
}

impl RelyingParty {
    /// 公開 URL がホスト名でなければ `None`。IP アドレスではパスキーを使えない
    pub fn of(public_url: &Url) -> Option<Self> {
        match public_url.host()? {
            Host::Domain(name) => Some(Self {
                id: name.into(),
                origin: public_url.origin().ascii_serialization(),
            }),
            _ => None,
        }
    }

    /// 応答がこのサーバの画面で作られたことを確かめ、何に対する応答か（challenge）を返す
    ///
    /// それが出した値かどうかは、呼び出した側が確かめる。
    fn challenge(&self, client_data: &[u8], kind: &str) -> Result<String, PasskeyError> {
        let data: ClientData =
            serde_json::from_slice(client_data).map_err(|_| PasskeyError("client data"))?;
        unless(data.kind == kind, "type")?;
        unless(data.origin == self.origin, "origin")?;
        unless(!data.cross_origin, "cross-origin")?;
        Ok(data.challenge)
    }

    /// `authenticatorData` の決まった長さの所を確かめ、フラグと署名の回数を返す
    fn flags_and_counter(&self, data: &[u8]) -> Result<(u8, u32), PasskeyError> {
        let (Some(rp), Some(flags), Some(counter)) = (
            data.get(..32),
            data.get(32),
            data.get(33..37).and_then(|bytes| bytes.try_into().ok()),
        ) else {
            return Err(PasskeyError("authenticator data"));
        };
        unless(rp == Sha256::digest(&self.id).as_slice(), "relying party")?;
        unless(flags & USER_PRESENT != 0, "user presence")?;
        unless(flags & USER_VERIFIED != 0, "user verification")?;
        unless(
            flags & BACKED_UP == 0 || flags & BACKUP_ELIGIBLE != 0,
            "backup state",
        )?;
        Ok((*flags, u32::from_be_bytes(counter)))
    }
}

impl Registration {
    pub fn challenge(&self, server: &RelyingParty) -> Result<String, PasskeyError> {
        server.challenge(&decode(&self.client_data)?, "webauthn.create")
    }

    pub fn verify(&self, server: &RelyingParty) -> Result<NewPasskey, PasskeyError> {
        let data = decode(&self.authenticator_data)?;
        let (flags, counter) = server.flags_and_counter(&data)?;
        unless(flags & HAS_CREDENTIAL != 0, "credential")?;
        // 37 からは、機種の ID（16 バイト）、資格情報の ID の長さ（2 バイト）、資格情報の ID
        let length = data
            .get(53..55)
            .and_then(|bytes| bytes.try_into().ok())
            .map(|bytes| usize::from(u16::from_be_bytes(bytes)))
            .ok_or(PasskeyError("credential"))?;
        let credential_id = data
            .get(55..55 + length)
            .ok_or(PasskeyError("credential"))?;
        unless(
            (1..=MAX_CREDENTIAL_ID).contains(&length) && credential_id == decode(&self.id)?,
            "credential ID",
        )?;
        let public_key = decode(&self.public_key)?;
        verifier(&public_key)?;
        Ok(NewPasskey {
            credential_id: credential_id.into(),
            public_key,
            counter,
        })
    }
}

impl Login {
    pub fn credential_id(&self) -> Result<Vec<u8>, PasskeyError> {
        decode(&self.id)
    }

    pub fn challenge(&self, server: &RelyingParty) -> Result<String, PasskeyError> {
        server.challenge(&decode(&self.client_data)?, "webauthn.get")
    }

    /// `public_key` の持ち主の応答であることを確かめ、署名の回数を返す
    pub fn verify(&self, server: &RelyingParty, public_key: &[u8]) -> Result<u32, PasskeyError> {
        let mut signed = decode(&self.authenticator_data)?;
        let (_, counter) = server.flags_and_counter(&signed)?;
        signed.extend(Sha256::digest(decode(&self.client_data)?));
        verifier(public_key)?
            .verify(&signed, &decode(&self.signature)?)
            .map_err(|_| PasskeyError("signature"))?;
        Ok(counter)
    }
}

fn decode(value: &str) -> Result<Vec<u8>, PasskeyError> {
    URL_SAFE_NO_PAD
        .decode(value)
        .map_err(|_| PasskeyError("base64url"))
}

/// SubjectPublicKeyInfo（DER）の公開鍵。形から方式が決まる
fn verifier(info: &[u8]) -> Result<UnparsedPublicKey<Vec<u8>>, PasskeyError> {
    /// 楕円曲線の点（圧縮していない形）を収めた、P-256 の鍵
    const P256: &[u8] = &[
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
        0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ];
    const ED25519_KEY: &[u8] = &[
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    /// `rsaEncryption` と、引数の `NULL`
    const RSA: &[u8] = &[
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
    ];
    const SEQUENCE: u8 = 0x30;
    const BIT_STRING: u8 = 0x03;

    // dyn justified: `ring` が方式を選ぶ引数をこの型で受け取る
    let key = |algorithm: &'static dyn VerificationAlgorithm, bytes: &[u8]| {
        Ok(UnparsedPublicKey::new(algorithm, bytes.to_vec()))
    };
    unless(info.len() <= MAX_PUBLIC_KEY, "public key")?;
    if let Some(point) = info.strip_prefix(P256)
        && point.len() == 65
        && point[0] == 4
    {
        return key(&ECDSA_P256_SHA256_ASN1, point);
    }
    if let Some(bytes) = info.strip_prefix(ED25519_KEY)
        && bytes.len() == 32
    {
        return key(&ED25519, bytes);
    }
    let rsa = || {
        let (outer, []) = element(info, SEQUENCE)? else {
            return None;
        };
        let (algorithm, rest) = element(outer, SEQUENCE)?;
        let (bits, []) = element(rest, BIT_STRING)? else {
            return None;
        };
        bits.strip_prefix(&[0]).filter(|_| algorithm == RSA)
    };
    match rsa() {
        Some(bytes) => key(&RSA_PKCS1_2048_8192_SHA256, bytes),
        None => Err(PasskeyError("public key")),
    }
}

/// DER の先頭の要素の中身と、その後ろ
fn element(input: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (&first, rest) = input.split_first()?;
    let (&length, rest) = rest.split_first()?;
    let (length, rest) = match length {
        0..=0x7f => (usize::from(length), rest),
        0x81 => (usize::from(*rest.first()?), rest.get(1..)?),
        0x82 => (
            usize::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?)),
            rest.get(2..)?,
        ),
        _ => return None,
    };
    (first == tag).then_some(())?;
    rest.split_at_checked(length)
}

#[cfg(test)]
mod tests {
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair};
    use serde_json::json;

    use super::*;

    const ORIGIN: &str = "https://sync.example";
    const P256: &str = "3059301306072a8648ce3d020106082a8648ce3d030107034200";
    const ED25519_KEY: &str = "302a300506032b6570032100";

    fn server() -> RelyingParty {
        RelyingParty::of(&Url::parse("https://sync.example/").unwrap()).unwrap()
    }

    fn client_data(kind: &str, origin: &str) -> Vec<u8> {
        json!({ "type": kind, "challenge": "abc", "origin": origin })
            .to_string()
            .into_bytes()
    }

    fn data(host: &str, flags: u8, counter: u32) -> Vec<u8> {
        let mut data = Sha256::digest(host).to_vec();
        data.push(flags);
        data.extend(counter.to_be_bytes());
        data
    }

    fn info(prefix: &str, key: &[u8]) -> Vec<u8> {
        [&hex::decode(prefix).unwrap(), key].concat()
    }

    fn login(data: &[u8], client_data: &[u8], sign: impl Fn(&[u8]) -> Vec<u8>) -> Login {
        let signed = [data, &Sha256::digest(client_data)].concat();
        Login {
            id: String::new(),
            client_data: URL_SAFE_NO_PAD.encode(client_data),
            authenticator_data: URL_SAFE_NO_PAD.encode(data),
            signature: URL_SAFE_NO_PAD.encode(sign(&signed)),
            user_handle: None,
        }
    }

    #[test]
    fn only_a_right_signature_logs_in() {
        let random = SystemRandom::new();
        let algorithm = &ECDSA_P256_SHA256_ASN1_SIGNING;
        let made = EcdsaKeyPair::generate_pkcs8(algorithm, &random).unwrap();
        let ec = EcdsaKeyPair::from_pkcs8(algorithm, made.as_ref(), &random).unwrap();
        let made = Ed25519KeyPair::generate_pkcs8(&random).unwrap();
        let ed = Ed25519KeyPair::from_pkcs8(made.as_ref()).unwrap();
        let ec_key = info(P256, ec.public_key().as_ref());
        let ed_key = info(ED25519_KEY, ed.public_key().as_ref());
        let sign_ec = |bytes: &[u8]| ec.sign(&random, bytes).unwrap().as_ref().to_vec();
        let sign_ed = |bytes: &[u8]| ed.sign(bytes).as_ref().to_vec();

        let client = client_data("webauthn.get", ORIGIN);
        let good = data("sync.example", USER_PRESENT | USER_VERIFIED, 7);
        assert_eq!(
            login(&good, &client, sign_ec).verify(&server(), &ec_key),
            Ok(7)
        );
        assert_eq!(
            login(&good, &client, sign_ed).verify(&server(), &ed_key),
            Ok(7)
        );
        let wrong = Err(PasskeyError("signature"));
        assert_eq!(
            login(&good, &client, sign_ed).verify(&server(), &ec_key),
            wrong
        );
        // 署名した後で、値を差し替える
        let mut changed = login(&good, &client, sign_ec);
        changed.client_data = URL_SAFE_NO_PAD.encode(client_data("webauthn.get", "https://x"));
        assert_eq!(changed.verify(&server(), &ec_key), wrong);

        for (data, problem) in [
            (data("evil.example", 0x05, 7), "relying party"),
            (data("sync.example", USER_VERIFIED, 7), "user presence"),
            (data("sync.example", USER_PRESENT, 7), "user verification"),
            (data("sync.example", 0x05 | BACKED_UP, 7), "backup state"),
            (vec![0; 36], "authenticator data"),
        ] {
            let result = login(&data, &client, sign_ec).verify(&server(), &ec_key);
            assert_eq!(result, Err(PasskeyError(problem)));
        }
    }

    #[test]
    fn answers_from_other_pages_are_refused() {
        let challenge = |client: &[u8]| login(&[], client, |_| Vec::new()).challenge(&server());
        assert_eq!(
            challenge(&client_data("webauthn.get", ORIGIN)).as_deref(),
            Ok("abc")
        );
        for (client, problem) in [
            (client_data("webauthn.create", ORIGIN), "type"),
            (
                client_data("webauthn.get", "https://evil.example"),
                "origin",
            ),
            (client_data("webauthn.get", "http://sync.example"), "origin"),
            (b"{}".to_vec(), "client data"),
            (
                json!({ "type": "webauthn.get", "challenge": "abc", "origin": ORIGIN,
                        "crossOrigin": true })
                .to_string()
                .into_bytes(),
                "cross-origin",
            ),
        ] {
            assert_eq!(challenge(&client), Err(PasskeyError(problem)));
        }
    }

    #[test]
    fn keys_of_other_forms_are_refused() {
        // 2048 ビットの RSA の鍵の入れ物
        let bits = [&[0u8][..], &[1; 270]].concat();
        let string = [&[0x03, 0x82, 0x01, 0x0f][..], &bits].concat();
        let algorithm = hex::decode("300d06092a864886f70d0101010500").unwrap();
        let rsa = [&[0x30, 0x82, 0x01, 0x22][..], &algorithm, &string].concat();
        assert!(verifier(&rsa).is_ok());
        assert!(verifier(&rsa[..rsa.len() - 1]).is_err());
        assert!(verifier(&[&rsa[..], &[0]].concat()).is_err());

        assert!(verifier(&info(P256, &[4; 65])).is_ok());
        assert!(verifier(&info(P256, &[2; 65])).is_err());
        assert!(verifier(&info(P256, &[4; 33])).is_err());
        assert!(verifier(&info(ED25519_KEY, &[4; 31])).is_err());
        assert!(verifier(&[]).is_err());
        assert!(verifier(&[0x30, 0x84, 0xff, 0xff, 0xff, 0xff]).is_err());
    }

    #[test]
    fn a_server_without_a_name_has_no_passkeys() {
        let of = |url: &str| RelyingParty::of(&Url::parse(url).unwrap());
        assert!(of("http://127.0.0.1:8080").is_none());
        assert!(of("https://[::1]").is_none());
        assert_eq!(of("http://localhost:8080").unwrap().id, "localhost");
        assert_eq!(
            of("https://sync.example:8443").unwrap().origin,
            "https://sync.example:8443"
        );
    }
}
