//! 設定ファイル（`flequit-server.toml`）
//!
//! 秘密の値は直接書かず、それを入れたファイルの場所を書く。相対パスは設定ファイルのフォルダから数える。

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::{fs, io};

use flequit_sync::ContentMode;
use serde::Deserialize;
use thiserror::Error;
use url::Url;

use crate::providers::{ClientSecret, Provider, ProviderKind, is_loopback, is_trustworthy};
use crate::secret::random_bytes;
use crate::store::StorageKey;

/// 保存量を数える単位
pub const MB: u64 = 1024 * 1024;

/// 人に見せる保存量
pub fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / MB as f64)
}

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

/// ログインと登録のしかた
#[derive(Clone, Debug)]
pub struct LoginSettings {
    pub registration: Registration,
    /// メールアドレスとパスワードでの登録とログインを受け付ける
    pub has_passwords: bool,
    pub providers: Vec<Provider>,
}

impl LoginSettings {
    /// パスワードだけを使う
    pub fn passwords(registration: Registration) -> Self {
        Self {
            registration,
            has_passwords: true,
            providers: Vec::new(),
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
    pub login: LoginSettings,
    /// 中身の方式の目標。変えると、変換してから運営者の命令で切り替える
    pub content: ContentMode,
    /// ブラウザの画面のファイルがあるフォルダ。あれば、ブラウザから使えるようにする。中身を読める方式でだけ働く
    pub web: Option<PathBuf>,
    /// 1 人が預けられるバイト数。無ければ限りが無い
    pub storage_limit: Option<u64>,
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
    web: Option<PathBuf>,
    storage_limit_mb: Option<NonZeroU32>,
    #[serde(default)]
    registration: Registration,
    #[serde(default = "default_password_login")]
    password_login: bool,
    #[serde(default)]
    providers: Vec<ProviderSection>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderSection {
    kind: Kind,
    name: String,
    label: Option<String>,
    issuer: Option<String>,
    client_id: String,
    client_secret_file: PathBuf,
    #[serde(default)]
    open_registration: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Oidc,
    GitHub,
}

impl ProviderSection {
    /// `is_local`: このコンピュータからだけ使うサーバ。試すときのために、発行者にも `http` を許す
    fn read(self, folder: &Path, is_local: bool) -> Result<Provider, ConfigError> {
        let invalid = |message: &str| {
            Err(ConfigError::Invalid(format!(
                "provider {:?}: {message}",
                self.name
            )))
        };
        let is_name = (1..=32).contains(&self.name.len())
            && self
                .name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
        if !is_name {
            return invalid("a name is up to 32 small letters, digits and hyphens");
        }
        let kind = match (self.kind, self.issuer) {
            (Kind::Oidc, Some(issuer)) => {
                let is_right = Url::parse(&issuer).is_ok_and(|url| {
                    is_trustworthy(&url, is_local)
                        && url.query().is_none()
                        && url.fragment().is_none()
                });
                if !is_right {
                    return invalid("issuer must be a URL that starts with https://");
                }
                ProviderKind::Oidc { issuer }
            }
            (Kind::GitHub, None) => ProviderKind::github(),
            (Kind::Oidc, None) => return invalid("issuer is missing"),
            (Kind::GitHub, Some(_)) => return invalid("issuer is only for kind = \"oidc\""),
        };
        let secret = read(&folder.join(self.client_secret_file))?;
        Ok(Provider {
            label: self.label.unwrap_or_else(|| self.name.clone()),
            name: self.name,
            kind,
            client_id: self.client_id,
            client_secret: ClientSecret::new(secret.trim()),
            is_open: self.open_registration,
        })
    }
}

fn default_password_login() -> bool {
    true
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
        let providers = file
            .providers
            .into_iter()
            .map(|section| section.read(folder, is_local))
            .collect::<Result<Vec<_>, _>>()?;
        for (index, provider) in providers.iter().enumerate() {
            let is_twin = |other: &Provider| {
                other.name == provider.name || other.issuer() == provider.issuer()
            };
            if providers[..index].iter().any(is_twin) {
                return invalid("two providers have the same name or issuer");
            }
        }
        if !file.password_login && providers.is_empty() {
            return invalid("nobody could log in: set password_login = true or add a provider");
        }
        Ok(Self {
            public_url,
            listen: file.listen,
            database_url,
            storage_key: read_storage_key(&folder.join(file.storage_key_file))?,
            login: LoginSettings {
                registration: file.registration,
                has_passwords: file.password_login,
                providers,
            },
            content: file.content,
            web: file.web.map(|web| folder.join(web)),
            storage_limit: file.storage_limit_mb.map(|mb| u64::from(mb.get()) * MB),
        })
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
        assert_eq!(config.login.registration, Registration::Invite);
        assert_eq!(config.content, ContentMode::Readable);
        assert!(config.web.is_none());
        assert_eq!(config.storage_limit, None);
        assert!(config.listen.ip().is_loopback());
    }

    #[test]
    fn the_storage_limit_is_in_megabytes() {
        let config = load(
            "public_url = \"https://sync.example\"\ndatabase_url = \"a\"\n\
             storage_key_file = \"storage.key\"\nstorage_limit_mb = 200\n",
        );
        assert_eq!(config.unwrap().storage_limit, Some(200 * 1024 * 1024));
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
            "database_url = \"a\"\nstorage_limit_mb = 0",
            "database_url = \"a\"\nregistraton = \"open\"",
        ] {
            assert!(load(&format!("{rest}{line}\n")).is_err(), "{line}");
        }
    }

    #[test]
    fn providers_are_read_with_their_secrets() {
        let with = |rest: &str| {
            load(&format!(
                "public_url = \"https://sync.example\"\ndatabase_url = \"a\"\n\
                 storage_key_file = \"storage.key\"\n{rest}"
            ))
        };
        let google = "[[providers]]\nkind = \"oidc\"\nname = \"google\"\nlabel = \"Google\"\n\
                      issuer = \"https://accounts.google.com\"\nclient_id = \"id\"\n\
                      client_secret_file = \"database\"\n";
        let github = "[[providers]]\nkind = \"github\"\nname = \"github\"\nclient_id = \"id\"\n\
                      client_secret_file = \"database\"\nopen_registration = true\n";
        let login = with(&format!("password_login = false\n{google}{github}"))
            .unwrap()
            .login;
        assert!(!login.has_passwords);
        let [first, second] = &login.providers[..] else {
            panic!("{login:?}");
        };
        assert_eq!(first.issuer(), "https://accounts.google.com");
        assert_eq!((&*first.label, first.is_open), ("Google", false));
        assert_eq!(second.issuer(), "https://github.com");
        assert_eq!((&*second.label, second.is_open), ("github", true));

        for wrong in [
            "password_login = false\n".to_string(),
            format!("{google}{google}"),
            google.replace("https://", "http://"),
            google.replace("issuer", "# issuer"),
            google.replace("\"google\"", "\"Google/x\""),
            google.replace("\"database\"", "\"missing\""),
            github.replace("name", "issuer = \"https://x\"\nname"),
        ] {
            assert!(with(&wrong).is_err(), "{wrong}");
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
