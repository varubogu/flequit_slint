//! 変更の署名
//!
//! Automerge の変更のハッシュに端末鍵で署名し、文書の外の記録（`{文書}.sigs/{鍵 ID}.jsonl`）に置く。
//! 取り込む側は、記録の鎖と署名、鍵の一覧で、どの変更をどの②が書いたかを確かめる。
//!
//! ここにあるのは端末や同期の仕組みに依存しない部分（鍵、記録と鍵の一覧の形式、記録のファイル、検証）。
//! 秘密鍵の保存（OS の資格情報ストア）と、同期キューのワーカーからの書き込みは別に組み込む。
//!
//! 設計: `docs/ja/develop/design/data/change-signatures.md`、
//! `docs/ja/develop/design/data/authentication.md`（署名によるなりすまし防止）

mod document_signer;
mod error;
mod import;
mod key_list;
mod keys;
mod log;
mod record;
mod replay;
mod rules;
mod verify;

pub use document_signer::{Membership, SigningState, is_signable};
pub use error::SignatureError;
pub use import::{
    ImportReport, IncomingChange, QuarantineReason, QuarantinedChange, verify_incoming,
};
pub use key_list::{KeyEntry, KeyEntryOp, KeyList, KeyRole, ReceiveKey, ValidKey};
pub use keys::{KeyId, PublicKey, SecretKey, confirmation_code};
pub use log::{SignatureLog, SignatureWriter, signatures_dir, valid_prefix};
pub use record::{ChangeHash, RecordKind, SignatureRecord, SignedDocumentId};
pub use rules::document_rules;
pub use verify::{Authentication, ChangeClaim, authenticate};
