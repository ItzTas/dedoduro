use super::manifest::{self, Accepted, Manifest, digest};
use super::{Repository, SendError};
use crate::atomic;
use crate::client::Connection;
use crate::config::Dirs;
use crate::hook::Place;
use crate::render::flatten;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

#[derive(Deserialize)]
struct Listed {
    documents: Vec<Document>,
    obsolete: usize,
}

#[derive(Deserialize)]
struct Document {
    path: String,
    name: String,
    body: String,
    redacted: bool,
    obsolete: bool,
}

#[derive(Clone, Copy)]
pub struct Options {
    pub force: bool,
    pub obsolete: bool,
}

#[derive(Default)]
pub struct Pulled {
    pub written: usize,
    pub already_there: usize,
    pub kept: usize,
    pub failed: usize,
    pub obsolete_left: usize,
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
            let sent = flatten(&format!("{}{}", document.path, document.name));
            self.pulled.notes.push(format!(
                "{sent} is skipped, because it is not a .md file under docs/superpowers/"
            ));
            return;
        };
        let file = relative.to_string_lossy().into_owned();
        let local = match local_hash(self.root, &relative) {
            Ok(local) => local,
            Err(Obstacle::Link) => {
                self.pulled.notes.push(format!(
                    "{} is skipped, because it goes through a symbolic link",
                    flatten(&file)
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
        if document.obsolete {
            self.leave(&file, local == hash);
            return;
        }
        if local == hash {
            self.pulled.already_there += 1;
            self.accept(file, hash, document);
            return;
        }
        if document.redacted {
            self.keep_from_redacted(file, local);
            return;
        }
        let untouched = self
            .manifest
            .files
            .get(&file)
            .is_some_and(|accepted| accepted.hash == local && !accepted.redacted);
        if self.force || untouched {
            self.write(&relative, file, hash, document);
            return;
        }
        self.keep(file, local, &hash);
    }

    fn write(&mut self, relative: &Path, file: String, hash: String, document: &Document) {
        if let Err(error) = atomic::write(&self.root.join(relative), &document.body) {
            self.fail(&file, &format!("cannot be written: {error}"));
            return;
        }
        self.pulled.written += 1;
        self.accept(file, hash, document);
    }

    fn accept(&mut self, file: String, hash: String, document: &Document) {
        if document.redacted {
            self.pulled.notes.push(format!(
                "{} holds redacted secrets ([REDACTED:...]); put them back by hand",
                flatten(&file)
            ));
        }
        if document.obsolete {
            self.manifest.delete(file);
            return;
        }
        let accepted = Accepted {
            hash,
            redacted: false,
        };
        self.manifest.record(file, accepted);
    }

    fn leave(&mut self, file: &str, same: bool) {
        if same {
            self.pulled.already_there += 1;
            return;
        }
        self.pulled.kept += 1;
        self.pulled.notes.push(format!(
            "{} is kept, because the diary's copy is obsolete",
            flatten(file)
        ));
    }

    fn keep_from_redacted(&mut self, file: String, local: String) {
        self.pulled.kept += 1;
        self.pulled.notes.push(format!(
            "{} is kept, because the diary's copy has redacted secrets; dedo sync sends this version",
            flatten(&file)
        ));
        self.manifest.hold(file, local);
    }

    fn keep(&mut self, file: String, local: String, diary: &String) {
        self.pulled.kept += 1;
        let accepted = self.manifest.files.get(&file);
        if accepted.is_some_and(|accepted| accepted.hash == *diary) {
            let unsent = if self.manifest.is_held(&file, &local) {
                "not sent; dedo sync sends them"
            } else {
                "not sent yet; the next sync sends them"
            };
            self.pulled
                .notes
                .push(format!("{} has changes that were {unsent}", flatten(&file)));
            return;
        }
        let (differs, forced) = if accepted.is_some_and(|accepted| accepted.redacted) {
            (
                "differs from the diary and may hold a secret the diary does not have",
                " and loses the secret",
            )
        } else {
            ("differs from the diary", "")
        };
        self.pulled.notes.push(format!(
            "{} {differs}; dedo sync sends this version, dedo pull --force takes the diary's{forced}",
            flatten(&file)
        ));
        self.manifest.hold(file, local);
    }

    fn fail(&mut self, file: &str, reason: &str) {
        self.pulled.failed += 1;
        self.pulled
            .notes
            .push(format!("{}: {reason}", flatten(file)));
    }
}

pub fn pull(
    connection: &Connection,
    dirs: &Dirs,
    repository: &Repository,
    options: Options,
) -> Result<(Pulled, io::Result<()>), SendError> {
    let mut body = Map::new();
    Place::of(&repository.root, &dirs.home).describe(&mut body);
    body.insert("obsolete".into(), Value::Bool(options.obsolete));
    let listed: Listed = connection
        .client
        .post(&["api", "v1", "sync", "pull"], &Value::Object(body))?
        .json()?;
    let mut puller = Puller {
        root: &repository.root,
        manifest: manifest::load(dirs, repository, &connection.config.server),
        force: options.force,
        pulled: Pulled {
            obsolete_left: if options.obsolete { 0 } else { listed.obsolete },
            ..Pulled::default()
        },
    };
    for document in &listed.documents {
        puller.document(document);
    }
    let saved = manifest::save(dirs, repository, &puller.manifest);
    Ok((puller.pulled, saved))
}
