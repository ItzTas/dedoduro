pub mod claude_code;

use crate::atomic;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use time::OffsetDateTime;

pub struct Place {
    pub folder: String,
    pub git_remote: Option<String>,
}

impl Place {
    pub fn of(cwd: &Path, home: &Path) -> Self {
        Self {
            folder: tilde(&cwd.to_string_lossy(), home),
            git_remote: git_remote(cwd),
        }
    }

    pub fn describe(&self, body: &mut Map<String, Value>) {
        body.insert("cwd".into(), Value::String(self.folder.clone()));
        if let Some(remote) = &self.git_remote {
            body.insert("git_remote".into(), Value::String(remote.clone()));
        }
    }

    pub fn query(&self) -> Vec<(&'static str, &str)> {
        let mut pairs = vec![("cwd", self.folder.as_str())];
        if let Some(remote) = &self.git_remote {
            pairs.push(("git_remote", remote.as_str()));
        }
        pairs
    }
}

pub fn tilde(path: &str, home: &Path) -> String {
    let Ok(rest) = Path::new(path).strip_prefix(home) else {
        return path.to_owned();
    };
    if rest.as_os_str().is_empty() {
        return "~".to_owned();
    }
    format!("~/{}", rest.display())
}

pub fn git_remote(cwd: &Path) -> Option<String> {
    let dot_git = cwd
        .ancestors()
        .map(|directory| directory.join(".git"))
        .find(|candidate| candidate.exists())?;
    let config = fs::read_to_string(config_path(&dot_git)?).ok()?;
    origin_url(&config).map(|url| without_credentials(&url))
}

pub fn gitdir(dot_git: &Path) -> Option<PathBuf> {
    let pointer = fs::read_to_string(dot_git).ok()?;
    let target = pointer
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))?
        .trim();
    Some(dot_git.parent()?.join(target))
}

fn config_path(dot_git: &Path) -> Option<PathBuf> {
    if dot_git.is_dir() {
        return Some(dot_git.join("config"));
    }
    let gitdir = gitdir(dot_git)?;
    let Ok(common) = fs::read_to_string(gitdir.join("commondir")) else {
        return Some(gitdir.join("config"));
    };
    Some(gitdir.join(common.trim()).join("config"))
}

fn origin_url(config: &str) -> Option<String> {
    let mut in_origin = false;
    for line in config.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            in_origin = is_origin(header);
            continue;
        }
        if !in_origin {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("url") {
            return Some(value_of(value));
        }
    }
    None
}

fn is_origin(header: &str) -> bool {
    let Some((name, _)) = header.split_once(']') else {
        return false;
    };
    let section = name.split(char::is_whitespace).next().unwrap_or_default();
    section.eq_ignore_ascii_case("remote") && name[section.len()..].trim() == "\"origin\""
}

fn value_of(raw: &str) -> String {
    let mut quoted = false;
    let mut value = String::new();
    for character in raw.trim().chars() {
        match character {
            '"' => quoted = !quoted,
            '#' | ';' if !quoted => break,
            _ => value.push(character),
        }
    }
    value.trim().to_owned()
}

pub fn without_credentials(text: &str) -> String {
    let mut parts = text.split("://");
    let mut shown = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let authority_end = part.find('/').unwrap_or(part.len());
        let host = part[..authority_end].rfind('@').map_or(0, |at| at + 1);
        shown.push_str("://");
        shown.push_str(&part[host..]);
    }
    shown
}

fn is_file_stem(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub reminder: String,
    #[serde(with = "time::serde::rfc3339")]
    pub occurrence: OffsetDateTime,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SessionFile {
    pub project: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub since: OffsetDateTime,
    #[serde(default)]
    pub seen: Vec<Seen>,
    #[serde(default)]
    pub due_at_start: Vec<Seen>,
}

pub struct Sessions {
    dir: PathBuf,
}

impl Sessions {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, session: &str) -> io::Result<PathBuf> {
        if !is_file_stem(session) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the session id is not a plain identifier",
            ));
        }
        Ok(self.dir.join(format!("{session}.json")))
    }

    pub fn load(&self, session: &str) -> io::Result<Option<SessionFile>> {
        let text = match fs::read_to_string(self.path(session)?) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        serde_json::from_str(&text)
            .map(Some)
            .map_err(io::Error::other)
    }

    pub fn save(&self, session: &str, file: &SessionFile) -> io::Result<()> {
        let path = self.path(session)?;
        let text = serde_json::to_string(file).map_err(io::Error::other)?;
        atomic::write(&path, text)
    }

    pub fn start(
        &self,
        session: &str,
        project: Option<String>,
        due: Vec<Seen>,
        now: OffsetDateTime,
    ) -> io::Result<()> {
        let earlier = self.load(session).ok().flatten();
        let (since, seen) = earlier.map_or((now, Vec::new()), |file| (file.since, file.seen));
        self.save(
            session,
            &SessionFile {
                project,
                since,
                seen,
                due_at_start: due,
            },
        )
    }
}

pub struct PanelCache {
    dir: PathBuf,
}

impl PanelCache {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn folders(&self) -> PathBuf {
        self.dir.join("folders.json")
    }

    pub fn remember(&self, folder: &str, project_id: &str, panel: &str) -> io::Result<()> {
        if !is_file_stem(project_id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the project id is not a plain identifier",
            ));
        }
        fs::create_dir_all(&self.dir)?;
        let mut known = self.known_folders();
        known.insert(folder.to_owned(), Value::String(project_id.to_owned()));
        fs::write(self.folders(), Value::Object(known).to_string())?;
        fs::write(self.dir.join(format!("{project_id}.txt")), panel)
    }

    pub fn recall(&self, folder: &str) -> Option<String> {
        let known = self.known_folders();
        let project_id = known.get(folder)?.as_str()?;
        if !is_file_stem(project_id) {
            return None;
        }
        fs::read_to_string(self.dir.join(format!("{project_id}.txt"))).ok()
    }

    fn known_folders(&self) -> Map<String, Value> {
        let Ok(text) = fs::read_to_string(self.folders()) else {
            return Map::new();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }
}
