//! 端末の承認の依頼（`{同期フォルダ}/flequit/requests/{DeviceId}.json`）
//!
//! 新しい端末が自分の公開鍵を置き、既存の端末が確認コードを見比べて承認する。
//! 依頼はファイル名の端末だけが書き、承認・拒否した端末が消す。

use std::fs;

use flequit_model::types::id_types::{DeviceId, UserId};
use flequit_types::errors::repository_error::RepositoryError;
use serde::{Deserialize, Serialize};

use super::{SyncFolder, io, write_atomic};

/// 端末の承認の依頼
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRequest {
    pub v: u32,
    /// 参加したい②
    pub user_id: UserId,
    /// 依頼した端末（その端末の `AccountUser.device_id`）
    pub device_id: DeviceId,
    /// 端末鍵の公開鍵（16 進）
    pub public_key: String,
    /// 見分けるための端末名
    pub device_name: String,
}

impl SyncFolder {
    pub fn write_request(&self, request: &DeviceRequest) -> Result<(), RepositoryError> {
        let bytes = serde_json::to_vec_pretty(request)
            .map_err(|e| RepositoryError::SerializationError(e.to_string()))?;
        write_atomic(
            &self
                .requests_dir()
                .join(format!("{}.json", request.device_id)),
            &bytes,
        )
    }

    /// 読める依頼すべて（壊れたファイルは飛ばす）
    pub fn requests(&self) -> Result<Vec<DeviceRequest>, RepositoryError> {
        let entries = match fs::read_dir(self.requests_dir()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io(error)),
        };
        let mut requests = Vec::new();
        for entry in entries {
            let path = entry.map_err(io)?.path();
            if path.extension().is_some_and(|ext| ext == "json")
                && let Ok(text) = fs::read(&path)
                && let Ok(request) = serde_json::from_slice::<DeviceRequest>(&text)
                && path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    == Some(request.device_id.to_string())
            {
                requests.push(request);
            }
        }
        requests.sort_by(|a, b| a.device_name.cmp(&b.device_name));
        Ok(requests)
    }

    pub fn remove_request(&self, device_id: &DeviceId) -> Result<(), RepositoryError> {
        match fs::remove_file(self.requests_dir().join(format!("{device_id}.json"))) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io(error)),
        }
    }
}
