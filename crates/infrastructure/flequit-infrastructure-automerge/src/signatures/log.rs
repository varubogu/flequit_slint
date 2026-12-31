//! 署名の記録のファイル
//!
//! 文書ごと・鍵ごとに 1 ファイル（`{文書}.sigs/{鍵 ID}.jsonl`）。各端末は自分の鍵のファイルにだけ追記する。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::SignatureError;
use super::keys::{KeyId, PublicKey, SecretKey};
use super::record::{ChangeHash, RecordKind, SignatureRecord, SignedDocumentId};

/// 文書のファイル名（`project_{uuid}.automerge` 等）に対応する記録のディレクトリ
pub fn signatures_dir(automerge_dir: &Path, document_filename: &str) -> PathBuf {
    let stem = document_filename
        .strip_suffix(".automerge")
        .unwrap_or(document_filename);
    automerge_dir.join(format!("{stem}.sigs"))
}

/// 1 つの鍵の記録のファイル
#[derive(Clone, Debug)]
pub struct SignatureLog {
    pub key: KeyId,
    pub path: PathBuf,
}

impl SignatureLog {
    pub fn new(dir: &Path, key: KeyId) -> Self {
        Self {
            path: dir.join(format!("{}.jsonl", key.to_hex())),
            key,
        }
    }

    /// ディレクトリにある全員の記録のファイル。名前が鍵 ID でないファイルは読み飛ばす
    pub fn list(dir: &Path) -> Result<Vec<Self>, SignatureError> {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut logs = Vec::new();
        for entry in entries {
            let name = entry?.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".jsonl") else {
                continue;
            };
            if let Ok(key) = KeyId::from_hex(stem) {
                logs.push(Self::new(dir, key));
            }
        }
        logs.sort_by_key(|log| log.key);
        Ok(logs)
    }

    /// 先頭から読めるだけ読む。読めない行に当たったらそこで止める（鎖はそこで切れる）
    pub fn read(&self) -> Result<Vec<SignatureRecord>, SignatureError> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut records = Vec::new();
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            match SignatureRecord::from_json_line(line) {
                Ok(record) => records.push(record),
                Err(error) => {
                    tracing::warn!(path = %self.path.display(), %error, "signature log stops at an unreadable line");
                    break;
                }
            }
        }
        Ok(records)
    }

    /// 1 件を追記し、ディスクへ書き切るまで待つ
    pub fn append(&self, record: &SignatureRecord) -> Result<(), SignatureError> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(file, "{}", record.to_json_line())?;
        file.sync_all()?;
        Ok(())
    }
}

/// 鎖として正しく続いている先頭部分
///
/// 連番が 0 から 1 ずつ増え、`prev` が直前の記録のハッシュで、鍵と文書が合い、署名が正しい間だけ続く。
/// 最初に崩れた所から後は、正しく署名されていても使わない（抜け・差し替え・並べ替えを見逃さないため）。
pub fn valid_prefix<'a>(
    records: &'a [SignatureRecord],
    public: &PublicKey,
    doc: SignedDocumentId,
) -> &'a [SignatureRecord] {
    let key = public.key_id();
    let mut previous: Option<&SignatureRecord> = None;
    for (index, record) in records.iter().enumerate() {
        let linked = match previous {
            None => record.seq == 0 && record.prev.is_none(),
            Some(previous) => {
                record.seq == previous.seq + 1 && record.prev == Some(previous.record_hash())
            }
        };
        if !linked || record.key != key || record.doc != doc || !record.verify(public) {
            return &records[..index];
        }
        previous = Some(record);
    }
    records
}

/// 自分の鍵で 1 つの文書の記録を書く
#[derive(Debug)]
pub struct SignatureWriter<'a> {
    secret: &'a SecretKey,
    doc: SignedDocumentId,
    log: SignatureLog,
}

impl<'a> SignatureWriter<'a> {
    pub fn new(secret: &'a SecretKey, doc: SignedDocumentId, signatures_dir: &Path) -> Self {
        Self {
            secret,
            doc,
            log: SignatureLog::new(signatures_dir, secret.key_id()),
        }
    }

    /// 自分が作った変更のハッシュを 1 件の記録にして追記する。空なら何も書かない
    pub fn append_changes(
        &self,
        hashes: Vec<ChangeHash>,
    ) -> Result<Option<SignatureRecord>, SignatureError> {
        if hashes.is_empty() {
            return Ok(None);
        }
        self.append(RecordKind::Changes, hashes).map(Some)
    }

    /// 署名の導入前の変更を、今の先頭（heads）ごと引き受ける
    pub fn append_adopt(&self, heads: Vec<ChangeHash>) -> Result<SignatureRecord, SignatureError> {
        self.append(RecordKind::Adopt, heads)
    }

    fn append(
        &self,
        kind: RecordKind,
        hashes: Vec<ChangeHash>,
    ) -> Result<SignatureRecord, SignatureError> {
        let records = self.log.read()?;
        let public = self.secret.public_key();
        // 自分のファイルが途中で崩れていたら続きを書かない（壊れた鎖に足しても読む側は使えない）
        if valid_prefix(&records, &public, self.doc).len() != records.len()
            || self.log_has_unreadable_tail()?
        {
            return Err(SignatureError::BrokenLog(
                self.log.path.display().to_string(),
            ));
        }
        let record = SignatureRecord::sign(self.secret, kind, self.doc, records.last(), hashes);
        self.log.append(&record)?;
        Ok(record)
    }

    fn log_has_unreadable_tail(&self) -> Result<bool, SignatureError> {
        let text = match fs::read_to_string(&self.log.path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        Ok(text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .any(|line| SignatureRecord::from_json_line(line).is_err()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const DOC: SignedDocumentId = SignedDocumentId([3; 16]);

    #[test]
    fn the_signatures_dir_sits_beside_the_document() {
        let dir = signatures_dir(Path::new("/data/automerge"), "project_abc.automerge");
        assert_eq!(dir, Path::new("/data/automerge/project_abc.sigs"));
    }

    #[test]
    fn appended_records_form_a_valid_chain() {
        let temp = TempDir::new().unwrap();
        let key = SecretKey::generate();
        let writer = SignatureWriter::new(&key, DOC, temp.path());
        assert!(writer.append_changes(vec![]).unwrap().is_none());
        writer.append_changes(vec![[1; 32]]).unwrap();
        writer.append_changes(vec![[2; 32], [3; 32]]).unwrap();

        let logs = SignatureLog::list(temp.path()).unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].key, key.key_id());
        let records = logs[0].read().unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(valid_prefix(&records, &key.public_key(), DOC).len(), 2);
    }

    #[test]
    fn a_removed_or_reordered_record_cuts_the_chain_there() {
        let temp = TempDir::new().unwrap();
        let key = SecretKey::generate();
        let writer = SignatureWriter::new(&key, DOC, temp.path());
        for n in 0..3u8 {
            writer.append_changes(vec![[n; 32]]).unwrap();
        }
        let records = SignatureLog::new(temp.path(), key.key_id()).read().unwrap();

        let mut missing_middle = records.clone();
        missing_middle.remove(1);
        assert_eq!(
            valid_prefix(&missing_middle, &key.public_key(), DOC).len(),
            1
        );

        let mut swapped = records.clone();
        swapped.swap(1, 2);
        assert_eq!(valid_prefix(&swapped, &key.public_key(), DOC).len(), 1);

        assert_eq!(
            valid_prefix(&records, &key.public_key(), SignedDocumentId([4; 16])).len(),
            0,
            "records of another document are not accepted"
        );
    }

    #[test]
    fn an_unreadable_line_stops_reading_and_blocks_further_writes() {
        let temp = TempDir::new().unwrap();
        let key = SecretKey::generate();
        let writer = SignatureWriter::new(&key, DOC, temp.path());
        writer.append_changes(vec![[1; 32]]).unwrap();
        let log = SignatureLog::new(temp.path(), key.key_id());
        let mut file = OpenOptions::new().append(true).open(&log.path).unwrap();
        writeln!(file, "{{broken").unwrap();

        assert_eq!(log.read().unwrap().len(), 1);
        assert!(matches!(
            writer.append_changes(vec![[2; 32]]),
            Err(SignatureError::BrokenLog(_))
        ));
    }

    #[test]
    fn files_not_named_after_a_key_are_ignored() {
        let temp = TempDir::new().unwrap();
        fs::write(temp.path().join("notes.txt"), "x").unwrap();
        fs::write(temp.path().join("nothex.jsonl"), "x").unwrap();
        assert!(SignatureLog::list(temp.path()).unwrap().is_empty());
        assert!(
            SignatureLog::list(&temp.path().join("missing"))
                .unwrap()
                .is_empty()
        );
    }
}
