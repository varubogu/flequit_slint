//! Files inside a folder that is not reachable by path.
//!
//! On mobile, a folder the user picks is a reference the system resolves: a
//! Storage Access Framework tree on Android, a security-scoped bookmark on iOS.
//! Listing and copying whole files is all that both can do, and each call can
//! be slow (another app answers it), so callers work on a local copy.

use std::path::{Component, Path};

use crate::{PlatformError, PlatformResult};

/// One file below a listed folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderEntry {
    /// Relative to the picked folder, separated by `/`.
    pub path: String,
    /// `None` when the storage does not tell, for example for a file that is
    /// still only in the cloud.
    pub size: Option<u64>,
    /// Milliseconds since the epoch; `None` when the storage does not tell.
    pub modified: Option<i64>,
}

/// Reads and writes files in the folders [`crate::Platform::pick_folder`]
/// returned, across restarts.
///
/// `folder` is what `pick_folder` returned; `path` is relative to it and
/// separated by `/`. Every call blocks.
pub trait FolderStore: Send + Sync {
    /// Every file below `path`, however deep. Empty when `path` does not exist;
    /// an error when the folder itself is out of reach.
    fn list(&self, folder: &Path, path: &str) -> PlatformResult<Vec<FolderEntry>>;

    /// The contents, or `None` when there is no such file.
    fn read(&self, folder: &Path, path: &str) -> PlatformResult<Option<Vec<u8>>>;

    /// Replaces the file, creating the folders above it. Readers never see it
    /// half written where the storage can rename.
    fn write(&self, folder: &Path, path: &str, contents: &[u8]) -> PlatformResult<()>;

    /// Removes the file. Removing a missing one succeeds.
    fn remove(&self, folder: &Path, path: &str) -> PlatformResult<()>;
}

/// The reference a picked folder is remembered by.
#[allow(dead_code)] // Only the mobile backends call it.
pub(crate) fn folder_reference(folder: &Path) -> PlatformResult<&str> {
    folder.to_str().ok_or_else(|| PlatformError::Io {
        path: Some(folder.to_path_buf()),
        source: std::io::ErrorKind::InvalidInput.into(),
    })
}

/// Parses what both native bridges return: one `size \t modified \t path` line
/// per file, with -1 for an unknown number.
///
/// Other apps write to these folders, so a path that would lead out of the
/// folder is dropped.
#[allow(dead_code)] // Only the mobile backends call it.
pub(crate) fn parse_listing(text: &str) -> Vec<FolderEntry> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let size: i64 = fields.next()?.parse().ok()?;
            let modified: i64 = fields.next()?.parse().ok()?;
            let path = fields.next()?;
            let is_inside = !path.is_empty()
                && !path.contains('\\')
                && Path::new(path)
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)));
            is_inside.then(|| FolderEntry {
                path: path.to_string(),
                size: u64::try_from(size).ok(),
                modified: (modified >= 0).then_some(modified),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_keeps_unknown_numbers_apart_and_drops_paths_that_lead_out() {
        let listing = "12\t1700000000000\tflequit/devices/a/x.automerge\n\
                       -1\t-1\tflequit/devices/b/y.automerge\n\
                       1\t1\t../secret\n\
                       1\t1\t/etc/passwd\n\
                       1\t1\tflequit/../../secret\n\
                       broken\n";
        assert_eq!(
            parse_listing(listing),
            [
                FolderEntry {
                    path: "flequit/devices/a/x.automerge".into(),
                    size: Some(12),
                    modified: Some(1_700_000_000_000),
                },
                FolderEntry {
                    path: "flequit/devices/b/y.automerge".into(),
                    size: None,
                    modified: None,
                },
            ]
        );
    }
}
