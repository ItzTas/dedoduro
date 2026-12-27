use super::manifest::{Manifest, digest};
use super::{Folder, MAX_SYNC_FILE_BYTES, Repository};
use serde_json::{Value, json};
use std::fs::{self, DirEntry};
use std::path::{Path, PathBuf};

const UNREADABLE: &str = "cannot be read";
const LINK: &str = "a symbolic link";

pub(super) struct Content {
    body: String,
    hash: String,
}

pub(super) struct LocalChange {
    pub(super) file: String,
    pub(super) content: Option<Content>,
    keep_existing: bool,
}

impl LocalChange {
    pub(super) fn hash(&self) -> Option<&String> {
        self.content.as_ref().map(|content| &content.hash)
    }

    pub(super) fn payload(&self) -> Value {
        let split = self.file.rfind('/').map_or(0, |slash| slash + 1);
        let (path, name) = self.file.split_at(split);
        match &self.content {
            Some(content) => {
                json!({
                    "change": "present",
                    "path": path,
                    "name": name,
                    "body": content.body,
                    "keep_existing": self.keep_existing,
                })
            }
            None => json!({"change": "deleted", "path": path, "name": name}),
        }
    }
}

pub(super) struct Scan {
    pub(super) changes: Vec<LocalChange>,
    pub(super) skipped: Vec<(String, &'static str)>,
    pub(super) complete: bool,
    pub(super) dropped: Vec<String>,
}

struct Walk<'a> {
    root: &'a Path,
    manifest: &'a Manifest,
    by_command: bool,
    present: Vec<PathBuf>,
    found: Scan,
}

impl Walk<'_> {
    fn relative(&self, path: &Path) -> PathBuf {
        path.strip_prefix(self.root).unwrap_or(path).to_path_buf()
    }

    fn skip(&mut self, file: &Path, reason: &'static str) {
        self.found
            .skipped
            .push((file.to_string_lossy().into_owned(), reason));
    }

    fn unlisted(&mut self, folder: &Path) {
        self.found.complete = false;
        self.skip(&self.relative(folder), UNREADABLE);
    }

    fn folder(&mut self, folder: &Path) {
        let Ok(entries) = fs::read_dir(folder) else {
            self.unlisted(folder);
            return;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                self.unlisted(folder);
                continue;
            };
            self.entry(&entry);
        }
    }

    fn entry(&mut self, entry: &DirEntry) {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            self.unlisted(&path);
            return;
        };
        if kind.is_dir() {
            self.folder(&path);
            return;
        }
        let file = self.relative(&path);
        let markdown = entry.file_name().as_encoded_bytes().ends_with(b".md");
        if kind.is_symlink() {
            if markdown || path.is_dir() {
                self.skip(&file, LINK);
            }
            self.present.push(file);
            return;
        }
        if !markdown || !kind.is_file() {
            return;
        }
        self.present.push(file.clone());
        let Some(name) = file.to_str() else {
            self.skip(&file, "path is not utf-8");
            return;
        };
        match content(&path) {
            Ok(content) if self.settled(name, &content.hash) => {}
            Ok(content) => self.found.changes.push(LocalChange {
                file: name.to_owned(),
                content: Some(content),
                keep_existing: !self.by_command && !self.manifest.knows(name),
            }),
            Err(reason) => self.skip(&file, reason),
        }
    }

    fn settled(&self, file: &str, hash: &String) -> bool {
        let accepted = self.manifest.files.get(file);
        let accepted = accepted.filter(|accepted| accepted.hash == *hash);
        let held = self.manifest.is_held(file, hash);
        if self.by_command {
            return accepted.is_some_and(|accepted| !accepted.redacted) && !held;
        }
        accepted.is_some() || held
    }

    fn missing(&self, file: &str) -> bool {
        !self
            .present
            .iter()
            .any(|present| Path::new(file).starts_with(present))
    }

    fn deletions(&mut self) {
        let deleted = self
            .manifest
            .files
            .keys()
            .filter(|file| self.missing(file))
            .map(|file| LocalChange {
                file: file.clone(),
                content: None,
                keep_existing: false,
            });
        let deleted: Vec<LocalChange> = deleted.collect();
        self.found.changes.extend(deleted);
    }

    fn drop_held(&mut self) {
        let gone = self.manifest.held.keys().filter(|file| self.missing(file));
        self.found.dropped = gone.cloned().collect();
    }
}

fn content(path: &Path) -> Result<Content, &'static str> {
    const TOO_LARGE: &str = "over 1 MiB";
    let size = fs::metadata(path).map_err(|_| UNREADABLE)?.len();
    if size > MAX_SYNC_FILE_BYTES as u64 {
        return Err(TOO_LARGE);
    }
    let bytes = fs::read(path).map_err(|_| UNREADABLE)?;
    if bytes.len() > MAX_SYNC_FILE_BYTES {
        return Err(TOO_LARGE);
    }
    let hash = digest(&bytes);
    let body = String::from_utf8(bytes).map_err(|_| "not utf-8")?;
    Ok(Content { body, hash })
}

pub(super) fn scan(repository: &Repository, manifest: &Manifest, by_command: bool) -> Scan {
    let mut walk = Walk {
        root: &repository.root,
        manifest,
        by_command,
        present: Vec::new(),
        found: Scan {
            changes: Vec::new(),
            skipped: Vec::new(),
            complete: true,
            dropped: Vec::new(),
        },
    };
    match repository.folder() {
        Folder::Present => walk.folder(&repository.documents()),
        Folder::Missing => return walk.found,
        Folder::Link(path) => {
            walk.skip(&walk.relative(&path), LINK);
            return walk.found;
        }
        Folder::Unreadable(path) => {
            walk.unlisted(&path);
            return walk.found;
        }
    }
    if walk.found.complete {
        walk.drop_held();
    }
    if walk.found.complete && !repository.is_linked_worktree() {
        walk.deletions();
    }
    let mut found = walk.found;
    found.changes.sort_by(|a, b| a.file.cmp(&b.file));
    found.skipped.sort();
    found
}
