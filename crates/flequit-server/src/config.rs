//! 設定ファイル（`flequit-server.toml`）
//!
//! 秘密の値は直接書かず、それを入れたファイルの場所を書く。相対パスは設定ファイルのフォルダから数える。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::{fs, io};

use flequit_sync::ContentMode;
use serde::Deserialize;
use thiserror::Error;
use url::{Host, Url};

use crate::secret::random_bytes;
use crate::store::StorageKey;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0}: {1}")]
    Io(PathBuf, #[source] io::Error),
    #[error("{0}: {1}")]
    Syntax(PathBuf, #[source] Box<toml::de::Error>),
    #[error("{0}")]
    Invalid(String),
}

/// アカウントの登録をだれから受け付けるか
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Registration {
    Open,
    /// 管理者が作った招待を持つ人だけ
    #[default]
    Invite,
    Closed,
}

impl Registration {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Invite => "invite",
            Self::Closed => "closed",
        }
    }
}

/// 確かめ終えた設定
#[derive(Clone, Debug)]
pub struct Config {
    pub public_url: Url,
    pub listen: SocketAddr,
    pub database_url: String,
    pub storage_key: StorageKey,
    pub registration: Registration,
    /// 中身の方式の目標。変えると、変換してから運営者の命令で切り替える
    pub content: ContentMode,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    public_url: String,
    #[serde(default = "default_listen")]
    listen: SocketAddr,
    database_url: Option<String>,
    database_url_file: Option<PathBuf>,
    storage_key_file: PathBuf,
    #[serde(default = "default_content")]
    content: ContentMode,
    #[serde(default)]
    registration: Registration,
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8080))
}

fn default_content() -> ContentMode {
    ContentMode::Readable
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let file: File = toml::from_str(&read(path)?)
            .map_err(|e| ConfigError::Syntax(path.to_path_buf(), Box::new(e)))?;
        let folder = path.parent().unwrap_or(Path::new(""));
        let invalid = |message: &str| Err(ConfigError::Invalid(message.into()));

        let public_url = Url::parse(&file.public_url)
            .map_err(|e| ConfigError::Invalid(format!("public_url: {e}")))?;
        let is_local = file.listen.ip().is_loopback() && is_loopback(&public_url);
        match public_url.scheme() {
            "https" => {}
            "http" if is_local => {}
            _ => {
                return invalid(
                    "public_url must start with https:// unless the server is only reachable from \
                     this computer (both public_url and listen on a loopback address)",
                );
            }
        }
        if public_url.path() != "/"
            || public_url.query().is_some()
            || public_url.fragment().is_some()
        {
            return invalid("public_url must not have a path");
        }
        let database_url = match (file.database_url, file.database_url_file) {
            (Some(url), None) => url,
            (None, Some(path)) => read(&folder.join(path))?.trim().to_string(),
            _ => return invalid("set either database_url or database_url_file"),
        };
        Ok(Self {
            public_url,
            listen: file.listen,
            database_url,
            storage_key: read_storage_key(&folder.join(file.storage_key_file))?,
            registration: file.registration,
            content: file.content,
        })
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(name)) => name == "localhost",
        None => false,
    }
}

fn read(path: &Path) -> Result<String, ConfigError> {
    fs::read_to_string(path).map_err(|e| ConfigError::Io(path.to_path_buf(), e))
}

fn read_storage_key(path: &Path) -> Result<StorageKey, ConfigError> {
    hex::decode(read(path)?.trim())
        .ok()
        .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        .map(|bytes| StorageKey::from_bytes(&bytes))
        .ok_or_else(|| {
            ConfigError::Invalid(format!(
                "{} is not a storage key; make one with `flequit-server generate-key`",
                path.display()
            ))
        })
}

/// 保存時の鍵を新しく作って書く。持ち主だけが読める。すでにあるファイルは上書きしない
pub fn generate_storage_key(path: &Path) -> Result<(), ConfigError> {
    let failed = |error| ConfigError::Io(path.to_path_buf(), error);
    let folder = match path.parent() {
        Some(folder) if folder != Path::new("") => folder,
        _ => Path::new("."),
    };
    let mut file = tempfile::NamedTempFile::new_in(folder).map_err(failed)?;
    io::Write::write_all(
        &mut file,
        format!("{}\n", hex::encode(random_bytes::<32>())).as_bytes(),
    )
    .map_err(failed)?;
    file.persist_noclobber(path)
        .map_err(|error| failed(error.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(text: &str) -> Result<Config, ConfigError> {
        let folder = tempfile::tempdir().unwrap();
        generate_storage_key(&folder.path().join("storage.key")).unwrap();
        fs::write(folder.path().join("database"), "postgres://secret\n").unwrap();
        let path = folder.path().join("flequit-server.toml");
        fs::write(&path, text).unwrap();
        Config::load(&path)
    }

    #[test]
    fn a_short_file_is_enough() {
        let config = load(
            "public_url = \"https://sync.example\"\n\
             database_url_file = \"database\"\n\
             storage_key_file = \"storage.key\"\n",
        )
        .unwrap();
        assert_eq!(config.database_url, "postgres://secret");
        assert_eq!(config.registration, Registration::Invite);
        assert_eq!(config.content, ContentMode::Readable);
        assert!(config.listen.ip().is_loopback());
    }

    #[test]
    fn plain_http_is_only_for_this_computer() {
        let with = |url: &str, listen: &str| {
            load(&format!(
                "public_url = \"{url}\"\nlisten = \"{listen}\"\n\
                 database_url = \"sqlite://x.db\"\nstorage_key_file = \"storage.key\"\n"
            ))
        };
        assert!(with("http://localhost:8080", "127.0.0.1:8080").is_ok());
        assert!(with("https://sync.example", "0.0.0.0:8080").is_ok());
        assert!(with("http://localhost:8080", "0.0.0.0:8080").is_err());
        assert!(with("http://sync.example", "127.0.0.1:8080").is_err());
        assert!(with("https://sync.example/flequit", "127.0.0.1:8080").is_err());
    }

    #[test]
    fn mistakes_are_refused() {
        let rest = "public_url = \"https://sync.example\"\nstorage_key_file = \"storage.key\"\n";
        assert!(load(rest).is_err());
        for line in [
            "database_url = \"a\"\ndatabase_url_file = \"database\"",
            "database_url = \"a\"\ncontent = \"hidden\"",
            "database_url = \"a\"\nregistraton = \"open\"",
        ] {
            assert!(load(&format!("{rest}{line}\n")).is_err(), "{line}");
        }
    }

    #[test]
    fn a_storage_key_is_never_overwritten() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("storage.key");
        generate_storage_key(&path).unwrap();
        let made = fs::read_to_string(&path).unwrap();
        assert!(generate_storage_key(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), made);
    }
}
