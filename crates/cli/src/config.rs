use etcetera::base_strategy::{BaseStrategy, choose_base_strategy};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use time::Time;

#[derive(Debug, Clone)]
pub struct Dirs {
    pub home: PathBuf,
    pub config: PathBuf,
    pub cache: PathBuf,
    pub state: PathBuf,
    pub systemd_user: PathBuf,
}

impl Dirs {
    pub fn system() -> Result<Self, etcetera::HomeDirError> {
        let strategy = choose_base_strategy()?;
        Ok(Self {
            home: strategy.home_dir().to_path_buf(),
            config: strategy.config_dir().join("dedoduro"),
            cache: strategy.cache_dir().join("dedoduro"),
            state: strategy
                .state_dir()
                .unwrap_or_else(|| strategy.data_dir())
                .join("dedoduro"),
            systemd_user: strategy.config_dir().join("systemd").join("user"),
        })
    }

    pub fn unavailable() -> Self {
        let nowhere = PathBuf::from("/nonexistent/dedoduro");
        Self {
            home: nowhere.clone(),
            config: nowhere.clone(),
            cache: nowhere.clone(),
            state: nowhere.clone(),
            systemd_user: nowhere,
        }
    }

    fn config_file(&self) -> PathBuf {
        self.config.join("config.toml")
    }

    pub(crate) fn schedule_cache(&self) -> PathBuf {
        self.cache.join("notify").join("schedule.json")
    }

    pub(crate) fn inbox_file(&self) -> PathBuf {
        self.state.join("inbox.jsonl")
    }

    pub(crate) fn deliveries_file(&self) -> PathBuf {
        self.state.join("deliveries.jsonl")
    }

    pub(crate) fn sessions_dir(&self) -> PathBuf {
        self.cache.join("sessions")
    }

    pub(crate) fn sync_dir(&self) -> PathBuf {
        self.state.join("sync")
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Who {
    Owner,
    Agent,
    Anyone,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Urgency {
    Low,
    #[default]
    Normal,
    Critical,
}

impl Urgency {
    pub fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::Critical => "critical",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("quiet hours must look like 22:00-08:00")]
pub struct QuietHoursError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct QuietHours {
    start: Time,
    end: Time,
}

impl QuietHours {
    pub fn contains(&self, local: Time) -> bool {
        if self.start <= self.end {
            return self.start <= local && local < self.end;
        }
        local >= self.start || local < self.end
    }
}

fn clock_time(text: &str) -> Result<Time, QuietHoursError> {
    let (hour, minute) = text.split_once(':').ok_or(QuietHoursError)?;
    let hour = hour.parse().map_err(|_| QuietHoursError)?;
    let minute = minute.parse().map_err(|_| QuietHoursError)?;
    Time::from_hms(hour, minute, 0).map_err(|_| QuietHoursError)
}

impl std::str::FromStr for QuietHours {
    type Err = QuietHoursError;

    fn from_str(text: &str) -> Result<Self, QuietHoursError> {
        let (start, end) = text.split_once('-').ok_or(QuietHoursError)?;
        Ok(Self {
            start: clock_time(start)?,
            end: clock_time(end)?,
        })
    }
}

impl TryFrom<String> for QuietHours {
    type Error = QuietHoursError;

    fn try_from(text: String) -> Result<Self, QuietHoursError> {
        text.parse()
    }
}

impl From<QuietHours> for String {
    fn from(hours: QuietHours) -> Self {
        format!(
            "{:02}:{:02}-{:02}:{:02}",
            hours.start.hour(),
            hours.start.minute(),
            hours.end.hour(),
            hours.end.minute()
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyConfig {
    #[serde(deserialize_with = "at_least_one_minute")]
    pub interval_minutes: u32,
    pub desktop: bool,
    pub inbox: bool,
    pub desktop_who: Vec<Who>,
    pub quiet_hours: Option<QuietHours>,
    pub urgency: Urgency,
}

fn at_least_one_minute<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let minutes = u32::deserialize(deserializer)?;
    if minutes == 0 {
        return Err(D::Error::custom("interval_minutes must be at least 1"));
    }
    Ok(minutes)
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            interval_minutes: 15,
            desktop: true,
            inbox: true,
            desktop_who: vec![Who::Owner, Who::Anyone],
            quiet_hours: None,
            urgency: Urgency::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TestRunsConfig {
    pub record: bool,
    pub commands: Vec<String>,
    pub reports: Vec<String>,
}

impl Default for TestRunsConfig {
    fn default() -> Self {
        Self {
            record: true,
            commands: Vec::new(),
            reports: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub server: String,
    #[serde(default)]
    pub panel: PanelConfig,
    #[serde(default)]
    pub notify: NotifyConfig,
    #[serde(default)]
    pub test_runs: TestRunsConfig,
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
            panel: PanelConfig::default(),
            notify: NotifyConfig::default(),
            test_runs: TestRunsConfig::default(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::time;

    #[test]
    fn quiet_hours_parse_across_midnight() {
        let hours: QuietHours = "22:00-08:00".parse().unwrap();

        let cases = [
            (time!(21:59), false),
            (time!(22:00), true),
            (time!(23:30), true),
            (time!(00:00), true),
            (time!(07:59), true),
            (time!(08:00), false),
            (time!(08:05), false),
            (time!(12:00), false),
        ];
        for (local, quiet) in cases {
            assert_eq!(hours.contains(local), quiet, "{local}");
        }
    }

    #[test]
    fn quiet_hours_within_one_day() {
        let hours: QuietHours = "13:00-14:30".parse().unwrap();

        assert!(hours.contains(time!(13:00)));
        assert!(hours.contains(time!(14:29)));
        assert!(!hours.contains(time!(14:30)));
        assert!(!hours.contains(time!(12:59)));
    }

    #[test]
    fn quiet_hours_refuse_bad_text() {
        for text in [
            "",
            "22:00",
            "22:00-",
            "25:00-08:00",
            "22-08",
            "22:00-08:60",
            "a:b-c:d",
        ] {
            assert!(text.parse::<QuietHours>().is_err(), "{text}");
        }
    }

    #[test]
    fn notify_interval_zero_is_refused() {
        let refused =
            toml::from_str::<Config>("server = \"http://x\"\n[notify]\ninterval_minutes = 0\n")
                .unwrap_err();
        let one: Config =
            toml::from_str("server = \"http://x\"\n[notify]\ninterval_minutes = 1\n").unwrap();

        assert!(
            refused
                .to_string()
                .contains("interval_minutes must be at least 1"),
            "{refused}"
        );
        assert_eq!(one.notify.interval_minutes, 1);
    }

    #[test]
    fn notify_section_defaults_and_overrides() {
        let defaults: Config = toml::from_str("server = \"http://x\"\n").unwrap();
        let custom: Config = toml::from_str(
            "server = \"http://x\"\n[notify]\ninterval_minutes = 5\ndesktop = false\ndesktop_who = [\"agent\"]\nquiet_hours = \"22:00-08:00\"\nurgency = \"critical\"\n",
        )
        .unwrap();

        assert_eq!(defaults.notify.interval_minutes, 15);
        assert!(defaults.notify.desktop && defaults.notify.inbox);
        assert_eq!(defaults.notify.desktop_who, vec![Who::Owner, Who::Anyone]);
        assert_eq!(defaults.notify.quiet_hours, None);
        assert_eq!(defaults.notify.urgency, Urgency::Normal);
        assert_eq!(custom.notify.interval_minutes, 5);
        assert!(!custom.notify.desktop && custom.notify.inbox);
        assert_eq!(custom.notify.desktop_who, vec![Who::Agent]);
        assert_eq!(custom.notify.quiet_hours, "22:00-08:00".parse().ok());
        assert_eq!(custom.notify.urgency, Urgency::Critical);
    }

    #[test]
    fn test_runs_section_defaults_and_overrides() {
        let defaults: Config = toml::from_str("server = \"http://x\"\n").unwrap();
        let custom: Config = toml::from_str(
            "server = \"http://x\"\n[test_runs]\nrecord = false\ncommands = [\"make e2e\"]\nreports = [\"out/r.xml\"]\n",
        )
        .unwrap();

        assert!(defaults.test_runs.record);
        assert!(defaults.test_runs.commands.is_empty());
        assert!(defaults.test_runs.reports.is_empty());
        assert!(!custom.test_runs.record);
        assert_eq!(custom.test_runs.commands, ["make e2e"]);
        assert_eq!(custom.test_runs.reports, ["out/r.xml"]);
    }
}
