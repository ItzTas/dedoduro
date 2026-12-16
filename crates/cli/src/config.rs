use etcetera::base_strategy::{BaseStrategy, choose_base_strategy};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Dirs {
    pub home: PathBuf,
    pub config: PathBuf,
    pub cache: PathBuf,
}

impl Dirs {
    pub fn system() -> Result<Self, etcetera::HomeDirError> {
        let strategy = choose_base_strategy()?;
        Ok(Self {
            home: strategy.home_dir().to_path_buf(),
            config: strategy.config_dir().join("dedoduro"),
            cache: strategy.cache_dir().join("dedoduro"),
        })
    }

    pub fn unavailable() -> Self {
        let nowhere = PathBuf::from("/nonexistent/dedoduro");
        Self {
            home: nowhere.clone(),
            config: nowhere.clone(),
            cache: nowhere,
        }
    }

    fn config_file(&self) -> PathBuf {
        self.config.join("config.toml")
    }

    pub(crate) fn panel_cache(&self) -> PathBuf {
        self.cache.join("panel")
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Off,
    #[default]
    Minimal,
    Short,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PanelConfig {
    #[serde(default)]
    pub level: Level,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub server: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub panel: PanelConfig,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("{path} is not a valid configuration: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("cannot write {path}: {source}")]
    Write { path: PathBuf, source: io::Error },
    #[error("cannot encode the configuration: {0}")]
    Encode(#[from] toml::ser::Error),
}

impl Config {
    pub fn new(server: String) -> Self {
        Self {
            server,
            label: None,
            panel: PanelConfig::default(),
        }
    }

    pub fn load(dirs: &Dirs) -> Result<Option<Self>, ConfigError> {
        let path = dirs.config_file();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(ConfigError::Read { path, source }),
        };
        toml::from_str(&text)
            .map(Some)
            .map_err(|source| ConfigError::Parse { path, source })
    }

    pub fn save(&self, dirs: &Dirs) -> Result<(), ConfigError> {
        let path = dirs.config_file();
        let text = toml::to_string(self)?;
        write_file(&path, &text).map_err(|source| ConfigError::Write { path, source })
    }
}

fn write_file(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)
}
