use dedoduro_core::secret::Secret;
use serde::Deserialize;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use thiserror::Error;
use url::Url;

const DEFAULT_BIND: &str = "0.0.0.0:8080";

pub struct Config {
    pub bind: SocketAddr,
    pub public_url: Url,
    pub database_url: Secret,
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
}

#[derive(Deserialize)]
struct RawConfig {
    bind: Option<String>,
    public_url: Option<String>,
    database_url_file: Option<PathBuf>,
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
        Ok(Config {
            bind,
            public_url,
            database_url,
        })
    }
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
    use dedoduro_core::ids::RecordId;
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;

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
}
