use super::manifest::{self, Accepted, Manifest, digest};
use super::{Repository, SendError};
use crate::atomic;
use crate::client::Connection;
use crate::config::Dirs;
use crate::hook::Place;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

#[derive(Deserialize)]
struct Listed {
    documents: Vec<Document>,
}

#[derive(Deserialize)]
struct Document {
    path: String,
    name: String,
    body: String,
    redacted: bool,
}

#[derive(Default)]
pub struct Pulled {
    pub written: usize,
    pub already_there: usize,
    pub kept: usize,
    pub failed: usize,
    pub notes: Vec<String>,
}

enum Obstacle {
    Link,
    Failed(String),
}

fn normal_components(text: &str) -> Option<Vec<&OsStr>> {
    Path::new(text)
        .components()
        .map(|component| match component {
            Component::Normal(part) => Some(part),
            _ => None,
        })
        .collect()
}

fn target(path: &str, name: &str) -> Option<PathBuf> {
    let folder = normal_components(path)?;
    let [file] = normal_components(name)?[..] else {
        return None;
    };
    let inside = folder.starts_with(&[OsStr::new("docs"), OsStr::new("superpowers")]);
    let markdown = file.as_encoded_bytes().ends_with(b".md");
    (inside && markdown).then(|| folder.into_iter().chain([file]).collect())
}

fn exists(root: &Path, relative: &Path) -> Result<bool, Obstacle> {
    let mut path = root.to_path_buf();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        path.push(component);
        let found = match fs::symlink_metadata(&path) {
            Ok(found) => found,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(Obstacle::Failed(format!("cannot be read: {error}"))),
        };
        if found.is_symlink() {
            return Err(Obstacle::Link);
        }
        if components.peek().is_none() && !found.is_file() {
            let reason = "cannot be written: it is not a regular file";
            return Err(Obstacle::Failed(reason.to_owned()));
        }
    }
    Ok(true)
}

fn local_hash(root: &Path, relative: &Path) -> Result<Option<String>, Obstacle> {
    if !exists(root, relative)? {
        return Ok(None);
    }
    let bytes = fs::read(root.join(relative))
        .map_err(|error| Obstacle::Failed(format!("cannot be read: {error}")))?;
    Ok(Some(digest(&bytes)))
}

struct Puller<'a> {
    root: &'a Path,
    manifest: Manifest,
    force: bool,
    pulled: Pulled,
}

impl Puller<'_> {
    fn document(&mut self, document: &Document) {
        let Some(relative) = target(&document.path, &document.name) else {
            self.pulled.notes.push(format!(
                "{}{} is skipped, because it is not a .md file under docs/superpowers/",
                document.path, document.name
            ));
            return;
        };
        let file = relative.to_string_lossy().into_owned();
        let local = match local_hash(self.root, &relative) {
            Ok(local) => local,
            Err(Obstacle::Link) => {
                self.pulled.notes.push(format!(
                    "{file} is skipped, because it goes through a symbolic link"
                ));
                return;
            }
            Err(Obstacle::Failed(reason)) => {
                self.fail(&file, &reason);
                return;
            }
        };
        let hash = digest(document.body.as_bytes());
        let Some(local) = local else {
            self.write(&relative, file, hash, document);
            return;
        };
        if local == hash {
            self.pulled.already_there += 1;
            self.accept(file, hash, document.redacted);
            return;
        }
        if document.redacted {
            self.pulled.notes.push(format!(
                "{file} is kept, because the diary's copy has redacted secrets"
            ));
            self.keep(file, local);
            return;
        }
        if self.force || self.manifest.hash_of(&file) == Some(&local) {
            self.write(&relative, file, hash, document);
            return;
        }
        self.pulled.notes.push(format!(
            "{file} differs from the diary; keep it, or run dedo pull --force"
        ));
        self.keep(file, local);
    }

    fn write(&mut self, relative: &Path, file: String, hash: String, document: &Document) {
        if let Err(error) = atomic::write(&self.root.join(relative), &document.body) {
            self.fail(&file, &format!("cannot be written: {error}"));
            return;
        }
        self.pulled.written += 1;
        self.accept(file, hash, document.redacted);
    }

    fn accept(&mut self, file: String, hash: String, redacted: bool) {
        if redacted {
            self.pulled.notes.push(format!(
                "{file} holds redacted secrets ([REDACTED:...]); put them back by hand"
            ));
        }
        let accepted = Accepted {
            hash,
            redacted: false,
        };
        self.manifest.record(file, accepted);
    }

    fn keep(&mut self, file: String, local: String) {
        self.pulled.kept += 1;
        if self.manifest.hash_of(&file) != Some(&local) {
            self.manifest.hold(file, local);
        }
    }

    fn fail(&mut self, file: &str, reason: &str) {
        self.pulled.failed += 1;
        self.pulled.notes.push(format!("{file}: {reason}"));
    }
}

pub fn pull(
    connection: &Connection,
    dirs: &Dirs,
    repository: &Repository,
    force: bool,
) -> Result<(Pulled, io::Result<()>), SendError> {
    let mut body = Map::new();
    Place::of(&repository.root, &dirs.home).describe(&mut body);
    let listed: Listed = connection
        .client
        .post(&["api", "v1", "sync", "pull"], &Value::Object(body))?
        .json()?;
    let mut puller = Puller {
        root: &repository.root,
        manifest: manifest::load(dirs, repository, &connection.config.server),
        force,
        pulled: Pulled::default(),
    };
    for document in &listed.documents {
        puller.document(document);
    }
    let saved = manifest::save(dirs, repository, &puller.manifest);
    Ok((puller.pulled, saved))
}
