use crate::archive::seal::{KeyError, Keys};
use crate::oauth::secure_or_loopback;
use dedoduro_core::schedule::TimeZone;
use dedoduro_core::secret::Secret;
use serde::Deserialize;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use thiserror::Error;
use time::Time;
use time::macros::format_description;
use url::Url;

const DEFAULT_BIND: &str = "0.0.0.0:8080";
const DEFAULT_TIME_ZONE: &str = "UTC";
const DEFAULT_BUCKET: &str = "dedoduro";
const DEFAULT_REGION: &str = "us-east-1";
const DEFAULT_QUOTA_BYTES: u64 = 3_000_000_000;
const DEFAULT_ARCHIVE_API: &str = "https://api.github.com";
const DEFAULT_ARCHIVE_TIME: &str = "03:00";
const DEFAULT_MAX_ATTACHMENT_BYTES: u64 = 10_000_000;
const MAX_ARCHIVE_ATTACHMENT_BYTES: u64 = 35_000_000;

pub struct Config {
    pub bind: SocketAddr,
    pub public_url: Url,
    pub database_url: Secret,
    pub time_zone: TimeZone,
    pub storage: Option<StorageConfig>,
    pub oidc: Option<OidcConfig>,
    pub archive: Option<ArchiveConfig>,
}

#[derive(Debug)]
pub struct ArchiveConfig {
    pub api: Url,
    pub repository: String,
    pub token: Secret,
    pub keys: Keys,
    pub times: Vec<Time>,
    pub time_zone: TimeZone,
    pub max_attachment_bytes: u64,
}

pub struct OidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Secret,
    pub subject: String,
    pub name: String,
    pub only: bool,
}

pub struct StorageConfig {
    pub endpoint: Url,
    pub bucket: String,
    pub region: String,
    pub access_key_id: Secret,
    pub secret_access_key: Secret,
    pub quota_bytes: u64,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("cannot read the config file {path}")]
    ReadConfig {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid config file {path}")]
    ParseConfig {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("invalid bind address {0:?}")]
    InvalidBind(String),
    #[error("missing required key `public_url`")]
    MissingPublicUrl,
    #[error("`public_url` is not a valid URL")]
    InvalidPublicUrl,
    #[error("no database URL: set the DATABASE_URL environment variable or `database_url_file`")]
    MissingDatabaseUrl,
    #[error("cannot read the file named by `database_url_file` ({path})")]
    ReadDatabaseUrlFile {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("the database URL given by {origin} is not a valid URL")]
    InvalidDatabaseUrl { origin: &'static str },
    #[error("`time_zone` is not a known IANA time zone: {0:?}")]
    UnknownTimeZone(String),
    #[error("missing required key `endpoint` in [storage]")]
    MissingStorageEndpoint,
    #[error("`endpoint` in [storage] is not a valid URL")]
    InvalidStorageEndpoint,
    #[error("no {name}: set the {variable} environment variable or `{file_key}`")]
    MissingSecret {
        name: &'static str,
        variable: &'static str,
        file_key: &'static str,
    },
    #[error("cannot read the file named by `{file_key}` ({path})")]
    ReadSecretFile {
        file_key: &'static str,
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("the {name} given by {origin} is empty or contains whitespace")]
    InvalidSecret { name: &'static str, origin: String },
    #[error("`issuer` in [auth.oidc] must be an https URL, or http on a loopback host")]
    InvalidOidcIssuer,
    #[error("missing required key `{0}` in [auth.oidc]")]
    MissingOidcField(&'static str),
    #[error("missing required key `{0}` in [archive]")]
    MissingArchiveField(&'static str),
    #[error("`repository` in [archive] must look like owner/name")]
    InvalidArchiveRepository,
    #[error("`api_url` in [archive] must be an https URL, or http on a loopback host")]
    InvalidArchiveApiUrl,
    #[error("`times` in [archive] must list at least one HH:MM time, without repeats")]
    InvalidArchiveTimes,
    #[error("`max_attachment_bytes` in [archive] cannot be above {MAX_ARCHIVE_ATTACHMENT_BYTES}")]
    ArchiveAttachmentLimit,
    #[error("cannot use the archive identity given by {origin}")]
    ArchiveIdentity { origin: String, source: KeyError },
    #[error("cannot use the keys of [archive]")]
    ArchiveKeys(#[source] KeyError),
}

#[derive(Deserialize)]
struct RawConfig {
    bind: Option<String>,
    public_url: Option<String>,
    database_url_file: Option<PathBuf>,
    time_zone: Option<String>,
    storage: Option<RawStorage>,
    auth: Option<RawAuth>,
    archive: Option<RawArchive>,
}

#[derive(Deserialize)]
struct RawArchive {
    api_url: Option<String>,
    repository: Option<String>,
    token_file: Option<PathBuf>,
    identity_file: Option<PathBuf>,
    recovery_recipient: Option<String>,
    times: Option<Vec<String>>,
    max_attachment_bytes: Option<u64>,
}

#[derive(Deserialize)]
struct RawAuth {
    oidc: Option<RawOidc>,
}

#[derive(Deserialize)]
struct RawOidc {
    issuer: Option<String>,
    client_id: Option<String>,
    client_secret_file: Option<PathBuf>,
    subject: Option<String>,
    name: Option<String>,
    #[serde(default)]
    only: bool,
}

#[derive(Deserialize)]
struct RawStorage {
    endpoint: Option<String>,
    bucket: Option<String>,
    region: Option<String>,
    access_key_id_file: Option<PathBuf>,
    secret_access_key_file: Option<PathBuf>,
    quota_bytes: Option<u64>,
}

impl Config {
    pub fn load(path: &Path, env: &dyn Fn(&str) -> Option<String>) -> Result<Config, ConfigError> {
        let text = fs::read_to_string(path).map_err(|source| ConfigError::ReadConfig {
            path: path.to_path_buf(),
            source,
        })?;
        let raw: RawConfig = toml::from_str(&text).map_err(|source| ConfigError::ParseConfig {
            path: path.to_path_buf(),
            source,
        })?;
        let bind = raw.bind.as_deref().unwrap_or(DEFAULT_BIND);
        let bind = bind
            .parse()
            .map_err(|_| ConfigError::InvalidBind(bind.to_string()))?;
        let public_url = raw.public_url.ok_or(ConfigError::MissingPublicUrl)?;
        let public_url = Url::parse(&public_url).map_err(|_| ConfigError::InvalidPublicUrl)?;
        let database_url = database_url(env, raw.database_url_file.as_deref())?;
        let zone = raw.time_zone.as_deref().unwrap_or(DEFAULT_TIME_ZONE);
        let time_zone =
            TimeZone::get(zone).map_err(|_| ConfigError::UnknownTimeZone(zone.to_string()))?;
        let storage = raw
            .storage
            .map(|raw| storage_config(raw, env))
            .transpose()?;
        let oidc = raw
            .auth
            .and_then(|auth| auth.oidc)
            .map(|raw| oidc_config(raw, env))
            .transpose()?;
        let archive = raw
            .archive
            .map(|raw| archive_config(raw, env, time_zone.clone()))
            .transpose()?;
        Ok(Config {
            bind,
            public_url,
            database_url,
            time_zone,
            storage,
            oidc,
            archive,
        })
    }
}

fn archive_config(
    raw: RawArchive,
    env: &dyn Fn(&str) -> Option<String>,
    time_zone: TimeZone,
) -> Result<ArchiveConfig, ConfigError> {
    let repository = raw
        .repository
        .ok_or(ConfigError::MissingArchiveField("repository"))?;
    if !owner_and_name(&repository) {
        return Err(ConfigError::InvalidArchiveRepository);
    }
    let api = Url::parse(raw.api_url.as_deref().unwrap_or(DEFAULT_ARCHIVE_API))
        .ok()
        .filter(secure_or_loopback)
        .ok_or(ConfigError::InvalidArchiveApiUrl)?;
    let times = archive_times(
        raw.times
            .unwrap_or_else(|| vec![DEFAULT_ARCHIVE_TIME.to_string()]),
    )?;
    let max_attachment_bytes = raw
        .max_attachment_bytes
        .unwrap_or(DEFAULT_MAX_ATTACHMENT_BYTES);
    if max_attachment_bytes > MAX_ARCHIVE_ATTACHMENT_BYTES {
        return Err(ConfigError::ArchiveAttachmentLimit);
    }
    let token = secret(
        env,
        "archive GitHub token",
        "ARCHIVE_GITHUB_TOKEN",
        "token_file",
        raw.token_file.as_deref(),
    )?;
    let (identity, origin) = secret_text(
        env,
        "archive identity",
        "ARCHIVE_IDENTITY",
        "identity_file",
        raw.identity_file.as_deref(),
    )?;
    let recovery = raw
        .recovery_recipient
        .ok_or(ConfigError::MissingArchiveField("recovery_recipient"))?;
    let keys = Keys::new(&Secret::new(identity), &recovery)
        .map_err(|source| archive_key_error(source, origin))?;
    Ok(ArchiveConfig {
        api,
        repository,
        token,
        keys,
        times,
        time_zone,
        max_attachment_bytes,
    })
}

fn archive_key_error(source: KeyError, origin: String) -> ConfigError {
    if matches!(source, KeyError::Recovery | KeyError::RecoveryIsServer) {
        return ConfigError::ArchiveKeys(source);
    }
    ConfigError::ArchiveIdentity { origin, source }
}

fn owner_and_name(repository: &str) -> bool {
    let part = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    };
    repository
        .split_once('/')
        .is_some_and(|(owner, name)| part(owner) && part(name))
}

fn archive_times(texts: Vec<String>) -> Result<Vec<Time>, ConfigError> {
    let format = format_description!("[hour]:[minute]");
    let mut times = texts
        .iter()
        .map(|text| Time::parse(text, &format))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ConfigError::InvalidArchiveTimes)?;
    times.sort();
    let repeated = times.windows(2).any(|pair| pair[0] == pair[1]);
    if times.is_empty() || repeated {
        return Err(ConfigError::InvalidArchiveTimes);
    }
    Ok(times)
}

fn oidc_field(value: Option<String>, key: &'static str) -> Result<String, ConfigError> {
    value
        .filter(|value| !value.is_empty())
        .ok_or(ConfigError::MissingOidcField(key))
}

fn oidc_config(
    raw: RawOidc,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<OidcConfig, ConfigError> {
    let issuer = oidc_field(raw.issuer, "issuer")?;
    let url = Url::parse(&issuer)
        .ok()
        .filter(secure_or_loopback)
        .ok_or(ConfigError::InvalidOidcIssuer)?;
    let client_id = oidc_field(raw.client_id, "client_id")?;
    let subject = oidc_field(raw.subject, "subject")?;
    let client_secret = secret(
        env,
        "OIDC client secret",
        "OIDC_CLIENT_SECRET",
        "client_secret_file",
        raw.client_secret_file.as_deref(),
    )?;
    let name = raw
        .name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| url.host_str().unwrap_or_default().to_owned());
    Ok(OidcConfig {
        issuer,
        client_id,
        client_secret,
        subject,
        name,
        only: raw.only,
    })
}

fn storage_config(
    raw: RawStorage,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<StorageConfig, ConfigError> {
    let endpoint = raw.endpoint.ok_or(ConfigError::MissingStorageEndpoint)?;
    let endpoint = Url::parse(&endpoint).map_err(|_| ConfigError::InvalidStorageEndpoint)?;
    let access_key_id = secret(
        env,
        "S3 access key id",
        "S3_ACCESS_KEY_ID",
        "access_key_id_file",
        raw.access_key_id_file.as_deref(),
    )?;
    let secret_access_key = secret(
        env,
        "S3 secret access key",
        "S3_SECRET_ACCESS_KEY",
        "secret_access_key_file",
        raw.secret_access_key_file.as_deref(),
    )?;
    Ok(StorageConfig {
        endpoint,
        bucket: raw.bucket.unwrap_or_else(|| DEFAULT_BUCKET.to_string()),
        region: raw.region.unwrap_or_else(|| DEFAULT_REGION.to_string()),
        access_key_id,
        secret_access_key,
        quota_bytes: raw.quota_bytes.unwrap_or(DEFAULT_QUOTA_BYTES),
    })
}

fn secret(
    env: &dyn Fn(&str) -> Option<String>,
    name: &'static str,
    variable: &'static str,
    file_key: &'static str,
    file: Option<&Path>,
) -> Result<Secret, ConfigError> {
    let (value, origin) = secret_text(env, name, variable, file_key, file)?;
    checked_secret(value, name, origin)
}

fn secret_text(
    env: &dyn Fn(&str) -> Option<String>,
    name: &'static str,
    variable: &'static str,
    file_key: &'static str,
    file: Option<&Path>,
) -> Result<(String, String), ConfigError> {
    if let Some(value) = env(variable) {
        return Ok((value, format!("the {variable} environment variable")));
    }
    let path = file.ok_or(ConfigError::MissingSecret {
        name,
        variable,
        file_key,
    })?;
    let content = fs::read_to_string(path).map_err(|source| ConfigError::ReadSecretFile {
        file_key,
        path: path.to_path_buf(),
        source,
    })?;
    Ok((content.trim().to_string(), format!("`{file_key}`")))
}

fn checked_secret(
    value: String,
    name: &'static str,
    origin: String,
) -> Result<Secret, ConfigError> {
    if value.is_empty() || value.contains(char::is_whitespace) {
        return Err(ConfigError::InvalidSecret { name, origin });
    }
    Ok(Secret::new(value))
}

fn database_url(
    env: &dyn Fn(&str) -> Option<String>,
    file: Option<&Path>,
) -> Result<Secret, ConfigError> {
    if let Some(value) = env("DATABASE_URL") {
        return checked(value, "the DATABASE_URL environment variable");
    }
    let path = file.ok_or(ConfigError::MissingDatabaseUrl)?;
    let content = fs::read_to_string(path).map_err(|source| ConfigError::ReadDatabaseUrlFile {
        path: path.to_path_buf(),
        source,
    })?;
    checked(content.trim().to_string(), "`database_url_file`")
}

fn checked(value: String, origin: &'static str) -> Result<Secret, ConfigError> {
    if Url::parse(&value).is_err() {
        return Err(ConfigError::InvalidDatabaseUrl { origin });
    }
    Ok(Secret::new(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::seal::generate;
    use dedoduro_core::ids::{RecordId, VersionId};
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use time::macros::time;

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("dedoduro-config-{}", RecordId::new()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, name: &str, content: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn env_database_url_wins_over_file() {
        let dir = Dir::new();
        let secret_file = dir.write("db", "postgres://file-user:file-pass@db/diary\n");
        let config_file = dir.write(
            "dedodurod.toml",
            &format!(
                "public_url = \"https://diary.example\"\ndatabase_url_file = \"{}\"\n",
                secret_file.display()
            ),
        );
        let env = env_of(&[("DATABASE_URL", "postgres://env-user:env-pass@db/diary")]);

        let config = Config::load(&config_file, &env).unwrap();

        assert_eq!(
            config.database_url.expose(),
            "postgres://env-user:env-pass@db/diary"
        );
        assert_eq!(config.public_url.as_str(), "https://diary.example/");
        assert_eq!(config.bind.to_string(), "0.0.0.0:8080");
    }

    #[test]
    fn database_url_comes_from_the_file_without_the_trailing_newline() {
        let dir = Dir::new();
        let secret_file = dir.write("db", "postgres://file-user:file-pass@db/diary\n");
        let config_file = dir.write(
            "dedodurod.toml",
            &format!(
                "bind = \"127.0.0.1:9000\"\npublic_url = \"https://diary.example\"\ndatabase_url_file = \"{}\"\n",
                secret_file.display()
            ),
        );

        let config = Config::load(&config_file, &env_of(&[])).unwrap();

        assert_eq!(
            config.database_url.expose(),
            "postgres://file-user:file-pass@db/diary"
        );
        assert_eq!(config.bind.to_string(), "127.0.0.1:9000");
    }

    #[test]
    fn missing_public_url_names_the_key() {
        let dir = Dir::new();
        let config_file = dir.write("dedodurod.toml", "bind = \"127.0.0.1:9000\"\n");
        let env = env_of(&[("DATABASE_URL", "postgres://u:p@db/diary")]);

        let error = Config::load(&config_file, &env).err().unwrap();

        assert!(error.to_string().contains("public_url"), "{error}");
    }

    #[test]
    fn database_url_error_shows_no_value() {
        let dir = Dir::new();
        let secret_file = dir.write("db", "hunter2-not-a-url");
        let config_file = dir.write(
            "dedodurod.toml",
            &format!(
                "public_url = \"https://diary.example\"\ndatabase_url_file = \"{}\"\n",
                secret_file.display()
            ),
        );

        let error = Config::load(&config_file, &env_of(&[])).err().unwrap();

        let text = error.to_string();
        assert!(text.contains("database_url_file"), "{text}");
        assert!(!text.contains("hunter2"), "{text}");
    }

    fn storage_file(dir: &Dir, extra: &str) -> PathBuf {
        let key_id = dir.write("key-id", "file-key-id\n");
        let secret = dir.write("secret", "file-secret\n");
        dir.write(
            "dedodurod.toml",
            &format!(
                "public_url = \"https://diary.example\"\n[storage]\nendpoint = \"http://127.0.0.1:8333\"\naccess_key_id_file = \"{}\"\nsecret_access_key_file = \"{}\"\n{extra}",
                key_id.display(),
                secret.display()
            ),
        )
    }

    const DB: (&str, &str) = ("DATABASE_URL", "postgres://u:p@db/diary");

    #[test]
    fn storage_env_keys_win_over_files() {
        let dir = Dir::new();
        let config_file = storage_file(&dir, "bucket = \"vault\"\nquota_bytes = 5\n");
        let env = env_of(&[
            DB,
            ("S3_ACCESS_KEY_ID", "env-key-id"),
            ("S3_SECRET_ACCESS_KEY", "env-secret"),
        ]);

        let storage = Config::load(&config_file, &env).unwrap().storage.unwrap();

        assert_eq!(storage.access_key_id.expose(), "env-key-id");
        assert_eq!(storage.secret_access_key.expose(), "env-secret");
        assert_eq!(storage.endpoint.as_str(), "http://127.0.0.1:8333/");
        assert_eq!(storage.bucket, "vault");
        assert_eq!(storage.quota_bytes, 5);
    }

    #[test]
    fn storage_keys_come_from_the_files_with_defaults() {
        let dir = Dir::new();
        let config_file = storage_file(&dir, "");

        let storage = Config::load(&config_file, &env_of(&[DB]))
            .unwrap()
            .storage
            .unwrap();

        assert_eq!(storage.access_key_id.expose(), "file-key-id");
        assert_eq!(storage.secret_access_key.expose(), "file-secret");
        assert_eq!(storage.bucket, "dedoduro");
        assert_eq!(storage.region, "us-east-1");
        assert_eq!(storage.quota_bytes, 3_000_000_000);
    }

    #[test]
    fn time_zone_defaults_to_utc_and_reads_the_key() {
        let dir = Dir::new();
        let plain = dir.write("plain.toml", "public_url = \"https://diary.example\"\n");
        let zoned = dir.write(
            "zoned.toml",
            "public_url = \"https://diary.example\"\ntime_zone = \"America/Sao_Paulo\"\n",
        );

        let default = Config::load(&plain, &env_of(&[DB])).unwrap();
        let named = Config::load(&zoned, &env_of(&[DB])).unwrap();

        assert_eq!(default.time_zone, TimeZone::default());
        assert_eq!(named.time_zone, TimeZone::get("America/Sao_Paulo").unwrap());
    }

    #[test]
    fn unknown_time_zone_is_named() {
        let dir = Dir::new();
        let config_file = dir.write(
            "dedodurod.toml",
            "public_url = \"https://diary.example\"\ntime_zone = \"Mars/Olympus\"\n",
        );

        let error = Config::load(&config_file, &env_of(&[DB])).err().unwrap();

        let text = error.to_string();
        assert!(text.contains("time_zone"), "{text}");
        assert!(text.contains("Mars/Olympus"), "{text}");
    }

    #[test]
    fn storage_section_is_optional() {
        let dir = Dir::new();
        let config_file = dir.write("dedodurod.toml", "public_url = \"https://diary.example\"\n");

        let config = Config::load(&config_file, &env_of(&[DB])).unwrap();

        assert!(config.storage.is_none());
    }

    #[test]
    fn storage_error_shows_no_key() {
        let dir = Dir::new();
        let key_id = dir.write("key-id", "file-key-id");
        let secret = dir.write("secret", "hunter2 with spaces");
        let config_file = dir.write(
            "dedodurod.toml",
            &format!(
                "public_url = \"https://diary.example\"\n[storage]\nendpoint = \"http://127.0.0.1:8333\"\naccess_key_id_file = \"{}\"\nsecret_access_key_file = \"{}\"\n",
                key_id.display(),
                secret.display()
            ),
        );

        let error = Config::load(&config_file, &env_of(&[DB])).err().unwrap();

        let text = error.to_string();
        assert!(text.contains("secret_access_key_file"), "{text}");
        assert!(!text.contains("hunter2"), "{text}");
    }

    #[test]
    fn storage_without_keys_names_the_variable_and_the_file_key() {
        let dir = Dir::new();
        let config_file = dir.write(
            "dedodurod.toml",
            "public_url = \"https://diary.example\"\n[storage]\nendpoint = \"http://127.0.0.1:8333\"\n",
        );

        let error = Config::load(&config_file, &env_of(&[DB])).err().unwrap();

        let text = error.to_string();
        assert!(text.contains("S3_ACCESS_KEY_ID"), "{text}");
        assert!(text.contains("access_key_id_file"), "{text}");
    }

    fn oidc_file(dir: &Dir, issuer: &str, secret: &str, extra: &str) -> PathBuf {
        let secret = dir.write("oidc-secret", secret);
        dir.write(
            "dedodurod.toml",
            &format!(
                "public_url = \"https://diary.example\"\n[auth.oidc]\nissuer = \"{issuer}\"\nclient_id = \"dedoduro\"\nclient_secret_file = \"{}\"\nsubject = \"owner-1234\"\n{extra}",
                secret.display()
            ),
        )
    }

    #[test]
    fn oidc_section_is_optional() {
        let dir = Dir::new();
        let config_file = dir.write("dedodurod.toml", "public_url = \"https://diary.example\"\n");

        let config = Config::load(&config_file, &env_of(&[DB])).unwrap();

        assert!(config.oidc.is_none());
    }

    #[test]
    fn oidc_env_secret_wins_over_file() {
        let dir = Dir::new();
        let config_file = oidc_file(&dir, "https://id.example/realms/me", "file-secret\n", "");
        let env = env_of(&[DB, ("OIDC_CLIENT_SECRET", "env-secret")]);

        let from_env = Config::load(&config_file, &env).unwrap().oidc.unwrap();
        let from_file = Config::load(&config_file, &env_of(&[DB]))
            .unwrap()
            .oidc
            .unwrap();

        assert_eq!(from_env.client_secret.expose(), "env-secret");
        assert_eq!(from_file.client_secret.expose(), "file-secret");
        assert_eq!(from_file.issuer, "https://id.example/realms/me");
        assert_eq!(from_file.client_id, "dedoduro");
        assert_eq!(from_file.subject, "owner-1234");
        assert_eq!(from_file.name, "id.example");
        assert!(!from_file.only);
    }

    #[test]
    fn oidc_reads_name_and_only() {
        let dir = Dir::new();
        let config_file = oidc_file(
            &dir,
            "http://127.0.0.1:8081",
            "file-secret",
            "name = \"Zitadel\"\nonly = true\n",
        );

        let oidc = Config::load(&config_file, &env_of(&[DB]))
            .unwrap()
            .oidc
            .unwrap();

        assert_eq!(oidc.issuer, "http://127.0.0.1:8081");
        assert_eq!(oidc.name, "Zitadel");
        assert!(oidc.only);
    }

    #[test]
    fn oidc_blank_name_falls_back_to_the_issuer_host() {
        let dir = Dir::new();
        for blank in ["name = \"\"\n", "name = \"  \"\n"] {
            let config_file = oidc_file(&dir, "https://id.example/realms/me", "secret", blank);

            let oidc = Config::load(&config_file, &env_of(&[DB]))
                .unwrap()
                .oidc
                .unwrap();

            assert_eq!(oidc.name, "id.example", "{blank}");
        }
    }

    #[test]
    fn oidc_issuer_must_be_https() {
        let dir = Dir::new();
        for issuer in ["http://id.example", "ftp://localhost", "not a url"] {
            let config_file = oidc_file(&dir, issuer, "file-secret", "");

            let error = Config::load(&config_file, &env_of(&[DB])).err().unwrap();

            assert!(
                matches!(error, ConfigError::InvalidOidcIssuer),
                "{issuer}: {error}"
            );
        }
        for issuer in ["http://localhost:8081", "http://[::1]:8081"] {
            let config_file = oidc_file(&dir, issuer, "file-secret", "");

            assert!(
                Config::load(&config_file, &env_of(&[DB])).is_ok(),
                "{issuer}"
            );
        }
    }

    #[test]
    fn oidc_needs_every_key() {
        let dir = Dir::new();
        let keys = [
            ("issuer", "issuer = \"https://id.example\""),
            ("client_id", "client_id = \"dedoduro\""),
            ("subject", "subject = \"owner-1234\""),
        ];
        for (missing, _) in keys {
            let section: Vec<&str> = keys
                .iter()
                .filter(|(key, _)| *key != missing)
                .map(|(_, line)| *line)
                .collect();
            let config_file = dir.write(
                "dedodurod.toml",
                &format!(
                    "public_url = \"https://diary.example\"\n[auth.oidc]\n{}\n",
                    section.join("\n")
                ),
            );
            let env = env_of(&[DB, ("OIDC_CLIENT_SECRET", "env-secret")]);

            let error = Config::load(&config_file, &env).err().unwrap();

            assert!(
                matches!(error, ConfigError::MissingOidcField(field) if field == missing),
                "{missing}: {error}"
            );
        }
    }

    #[test]
    fn oidc_error_shows_no_secret() {
        let dir = Dir::new();
        let config_file = oidc_file(&dir, "https://id.example", "hunter2 with spaces", "");

        let error = Config::load(&config_file, &env_of(&[DB])).err().unwrap();

        let text = error.to_string();
        assert!(text.contains("client_secret_file"), "{text}");
        assert!(!text.contains("hunter2"), "{text}");
    }

    fn recipient() -> String {
        age::pq::Identity::generate().to_public().to_string()
    }

    fn archive_file(dir: &Dir, repository: &str, extra: &str) -> PathBuf {
        let token = dir.write("archive-token", "file-token\n");
        let identity = dir.write("archive-identity", generate().expose());
        dir.write(
            "dedodurod.toml",
            &format!(
                "public_url = \"https://diary.example\"\n[archive]\nrepository = \"{repository}\"\ntoken_file = \"{}\"\nidentity_file = \"{}\"\nrecovery_recipient = \"{}\"\n{extra}",
                token.display(),
                identity.display(),
                recipient()
            ),
        )
    }

    fn archive_with(repository: &str, extra: &str) -> Result<ArchiveConfig, ConfigError> {
        let dir = Dir::new();
        let config_file = archive_file(&dir, repository, extra);
        Config::load(&config_file, &env_of(&[DB])).map(|config| config.archive.unwrap())
    }

    #[test]
    fn archive_section_is_optional() {
        let dir = Dir::new();
        let config_file = dir.write("dedodurod.toml", "public_url = \"https://diary.example\"\n");

        let config = Config::load(&config_file, &env_of(&[DB])).unwrap();

        assert!(config.archive.is_none());
    }

    #[test]
    fn archive_defaults() {
        let archive = archive_with("owner/name", "").unwrap();

        assert_eq!(archive.api.as_str(), "https://api.github.com/");
        assert_eq!(archive.repository, "owner/name");
        assert_eq!(archive.token.expose(), "file-token");
        assert_eq!(archive.times, [time!(03:00)]);
        assert_eq!(archive.max_attachment_bytes, 10_000_000);
        let shown = format!("{archive:?}");
        assert!(!shown.contains("file-token"), "{shown}");
        assert!(!shown.contains("AGE-SECRET-KEY"), "{shown}");
    }

    #[test]
    fn archive_times_are_in_the_configured_zone() {
        let dir = Dir::new();
        let config_file = archive_file(&dir, "owner/name", "");
        let text = fs::read_to_string(&config_file).unwrap();
        fs::write(
            &config_file,
            format!("time_zone = \"America/Sao_Paulo\"\n{text}"),
        )
        .unwrap();

        let archive = Config::load(&config_file, &env_of(&[DB]))
            .unwrap()
            .archive
            .unwrap();

        assert_eq!(
            archive.time_zone,
            TimeZone::get("America/Sao_Paulo").unwrap()
        );
    }

    #[test]
    fn archive_env_wins_over_files() {
        let dir = Dir::new();
        let config_file = archive_file(&dir, "owner/name", "");
        let identity = generate();
        let pairs = [
            DB,
            ("ARCHIVE_GITHUB_TOKEN", "env-token"),
            ("ARCHIVE_IDENTITY", identity.expose()),
        ];
        let env = env_of(&pairs);

        let archive = Config::load(&config_file, &env).unwrap().archive.unwrap();

        let version = VersionId::new();
        assert_eq!(archive.token.expose(), "env-token");
        assert_eq!(
            archive.keys.file_path(version),
            Keys::new(&identity, &recipient())
                .unwrap()
                .file_path(version)
        );
    }

    #[test]
    fn archive_needs_every_key() {
        let dir = Dir::new();
        let token = dir.write("archive-token", "file-token");
        let identity = dir.write("archive-identity", generate().expose());
        let lines = [
            ("repository", "repository = \"owner/name\"".to_string()),
            (
                "token_file",
                format!("token_file = \"{}\"", token.display()),
            ),
            (
                "identity_file",
                format!("identity_file = \"{}\"", identity.display()),
            ),
            (
                "recovery_recipient",
                format!("recovery_recipient = \"{}\"", recipient()),
            ),
        ];
        for (missing, _) in &lines {
            let section: Vec<&str> = lines
                .iter()
                .filter(|(key, _)| key != missing)
                .map(|(_, line)| line.as_str())
                .collect();
            let config_file = dir.write(
                "dedodurod.toml",
                &format!(
                    "public_url = \"https://diary.example\"\n[archive]\n{}\n",
                    section.join("\n")
                ),
            );

            let error = Config::load(&config_file, &env_of(&[DB])).err().unwrap();

            assert!(error.to_string().contains(missing), "{missing}: {error}");
        }
    }

    #[test]
    fn archive_repository_must_be_owner_and_name() {
        for repository in ["a", "a/b/c", "../x", "x/..", "./x", "a/ b", "/b", "a/", ""] {
            let error = archive_with(repository, "").err().unwrap();

            assert!(
                matches!(error, ConfigError::InvalidArchiveRepository),
                "{repository}: {error}"
            );
        }
        assert!(archive_with("Some-owner_1/.name.rs", "").is_ok());
    }

    #[test]
    fn archive_times_are_checked_and_sorted() {
        let sorted = archive_with("owner/name", "times = [\"15:30\", \"03:00\"]\n").unwrap();

        assert_eq!(sorted.times, [time!(03:00), time!(15:30)]);
        for times in [
            "[\"25:00\"]",
            "[\"3:00\"]",
            "[\"03:00:00\"]",
            "[]",
            "[\"03:00\", \"03:00\"]",
        ] {
            let error = archive_with("owner/name", &format!("times = {times}\n"))
                .err()
                .unwrap();

            assert!(
                matches!(error, ConfigError::InvalidArchiveTimes),
                "{times}: {error}"
            );
        }
    }

    #[test]
    fn archive_attachment_limit_has_a_ceiling() {
        let limit =
            |bytes: u64| archive_with("owner/name", &format!("max_attachment_bytes = {bytes}\n"));

        assert_eq!(limit(35_000_000).unwrap().max_attachment_bytes, 35_000_000);
        let error = limit(35_000_001).err().unwrap();
        assert_eq!(
            error.to_string(),
            "`max_attachment_bytes` in [archive] cannot be above 35000000"
        );
    }

    #[test]
    fn archive_api_url_must_be_secure_or_loopback() {
        for url in ["http://api.github.example", "ftp://localhost", "not a url"] {
            let error = archive_with("owner/name", &format!("api_url = \"{url}\"\n"))
                .err()
                .unwrap();

            assert!(
                matches!(error, ConfigError::InvalidArchiveApiUrl),
                "{url}: {error}"
            );
        }
        for url in ["https://github.example/api/v3", "http://127.0.0.1:9100"] {
            let archive = archive_with("owner/name", &format!("api_url = \"{url}\"\n")).unwrap();

            assert!(archive.api.as_str().starts_with(url), "{url}");
        }
    }

    #[test]
    fn archive_keys_are_checked_when_the_config_loads() {
        let dir = Dir::new();
        let config_file = archive_file(&dir, "owner/name", "");
        for identity in ["AGE-SECRET-KEY-PQ-1HUNTER2", "", "HUNTER2\nHUNTER2"] {
            let pairs = [DB, ("ARCHIVE_IDENTITY", identity)];

            let error = Config::load(&config_file, &env_of(&pairs)).err().unwrap();

            let shown = format!("{error} {error:?}");
            assert!(shown.contains("ARCHIVE_IDENTITY"), "{shown}");
            assert!(!shown.contains("HUNTER2"), "{shown}");
        }
        dir.write("archive-identity", "HUNTER2");

        let error = Config::load(&config_file, &env_of(&[DB])).err().unwrap();

        let shown = format!("{error} {error:?}");
        assert!(shown.contains("identity_file"), "{shown}");
        assert!(!shown.contains("HUNTER2"), "{shown}");
    }

    #[test]
    fn archive_recovery_recipient_is_checked_when_the_config_loads() {
        let dir = Dir::new();
        let token = dir.write("archive-token", "file-token");
        let identity = dir.write("archive-identity", generate().expose());
        let config_file = dir.write(
            "dedodurod.toml",
            &format!(
                "public_url = \"https://diary.example\"\n[archive]\nrepository = \"owner/name\"\ntoken_file = \"{}\"\nidentity_file = \"{}\"\nrecovery_recipient = \"age1nothing\"\n",
                token.display(),
                identity.display()
            ),
        );

        let error = Config::load(&config_file, &env_of(&[DB])).err().unwrap();

        assert!(
            matches!(error, ConfigError::ArchiveKeys(KeyError::Recovery)),
            "{error}"
        );
    }
}
