//! ブラウザの画面のファイル
//!
//! 起動のときに全部をメモリに読む。動いている間に置き換えられても、違う版が混ざらない。

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use axum::body::Bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// 初めに開くファイル
pub const INDEX: &str = "index.html";

#[derive(Debug, Error)]
pub enum PageError {
    #[error("{0}: {1}")]
    Io(PathBuf, #[source] io::Error),
    #[error("{0} has no {INDEX}: the folder has to hold the files of the web page")]
    NoIndex(PathBuf),
}

/// 配るファイル 1 つ
#[derive(Clone, Debug)]
pub struct PageFile {
    pub content_type: &'static str,
    pub body: Bytes,
    pub compressed: Bytes,
    /// 中身が同じかを、ブラウザが確かめる値
    pub tag: String,
}

/// 配るファイルすべて
#[derive(Clone, Debug, Default)]
pub struct PageFiles {
    /// 道筋は `/app/` からの相対。区切りは `/`
    files: BTreeMap<String, PageFile>,
    version: String,
}

/// 配ってよい種類。ほかのファイル（説明など）は無視する
fn content_type(path: &Path) -> Option<&'static str> {
    Some(match path.extension()?.to_str()? {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "ttf" => "font/ttf",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webmanifest" => "application/manifest+json",
        _ => return None,
    })
}

fn compress(body: &[u8]) -> io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(body)?;
    encoder.finish()
}

impl PageFiles {
    pub fn load(folder: &Path) -> Result<Self, PageError> {
        let mut files = BTreeMap::new();
        read_folder(folder, "", &mut files)?;
        if !files.contains_key(INDEX) {
            return Err(PageError::NoIndex(folder.into()));
        }
        let mut version = Sha256::new();
        for (path, file) in &files {
            version.update(path.as_bytes());
            version.update([0]);
            version.update(file.tag.as_bytes());
        }
        Ok(Self {
            files,
            version: hex::encode(&version.finalize()[..8]),
        })
    }

    pub fn get(&self, path: &str) -> Option<&PageFile> {
        self.files.get(path)
    }

    /// どれか 1 つでも変わると変わる値
    pub fn version(&self) -> &str {
        &self.version
    }
}

fn read_folder(
    folder: &Path,
    prefix: &str,
    files: &mut BTreeMap<String, PageFile>,
) -> Result<(), PageError> {
    let failed = |path: &Path| {
        let path = path.to_path_buf();
        move |error| PageError::Io(path, error)
    };
    for entry in fs::read_dir(folder).map_err(failed(folder))? {
        let path = entry.map_err(failed(folder))?.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let served_at = format!("{prefix}{name}");
        if path.is_dir() {
            read_folder(&path, &format!("{served_at}/"), files)?;
        } else if let Some(content_type) = content_type(&path) {
            let body = fs::read(&path).map_err(failed(&path))?;
            let file = PageFile {
                content_type,
                compressed: compress(&body).map_err(failed(&path))?.into(),
                // 圧縮したものとしないものに同じ値を付けるので、弱い比べ方にする
                tag: format!("W/\"{}\"", hex::encode(&Sha256::digest(&body)[..16])),
                body: body.into(),
            };
            files.insert(served_at, file);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_served_as_it_was_at_the_start() {
        let folder = tempfile::tempdir().unwrap();
        let write = |path: &str, body: &str| fs::write(folder.path().join(path), body).unwrap();
        assert!(matches!(
            PageFiles::load(folder.path()),
            Err(PageError::NoIndex(_))
        ));
        fs::create_dir(folder.path().join("pkg")).unwrap();
        write("index.html", "<p>");
        write("README.md", "not for the browser");
        write(".hidden.js", "x");
        write("pkg/app.wasm", "wasm");
        let files = PageFiles::load(folder.path()).unwrap();
        assert_eq!(
            files.get("pkg/app.wasm").unwrap().content_type,
            "application/wasm"
        );
        for missing in ["README.md", ".hidden.js", "pkg", "../index.html", ""] {
            assert!(files.get(missing).is_none(), "{missing}");
        }

        write("pkg/app.wasm", "newer");
        let newer = PageFiles::load(folder.path()).unwrap();
        assert_eq!(&files.get("pkg/app.wasm").unwrap().body[..], b"wasm");
        assert_ne!(newer.version(), files.version());
        assert_eq!(newer.get(INDEX).unwrap().tag, files.get(INDEX).unwrap().tag);
    }
}
