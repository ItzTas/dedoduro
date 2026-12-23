use super::manifest::{Manifest, digest};
use super::{Folder, MAX_SYNC_FILE_BYTES, Repository};
use serde_json::{Value, json};
use std::fs::{self, DirEntry};
use std::path::{Path, PathBuf};

const UNREADABLE: &str = "cannot be read";
const LINK: &str = "a symbolic link";

pub(super) struct Content {
    pub(super) body: String,
    pub(super) hash: String,
}

pub(super) struct LocalChange {
    pub(super) file: String,
    pub(super) content: Option<Content>,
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
                json!({"change": "present", "path": path, "name": name, "body": content.body})
            }
            None => json!({"change": "deleted", "path": path, "name": name}),
        }
    }
}

pub(super) struct Scan {
    pub(super) changes: Vec<LocalChange>,
    pub(super) skipped: Vec<(String, &'static str)>,
    pub(super) complete: bool,
}

struct Walk<'a> {
    root: &'a Path,
    manifest: &'a Manifest,
    include_held: bool,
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
            }),
            Err(reason) => self.skip(&file, reason),
        }
    }

    fn settled(&self, file: &str, hash: &String) -> bool {
        self.manifest.files.get(file) == Some(hash)
            || (!self.include_held && self.manifest.held.get(file) == Some(hash))
    }

    fn deletions(&mut self) {
        let gone = self
            .manifest
            .files
            .keys()
            .filter(|file| {
                !self
                    .present
                    .iter()
                    .any(|present| Path::new(file).starts_with(present))
            })
            .map(|file| LocalChange {
                file: file.clone(),
                content: None,
            });
        self.found.changes.extend(gone);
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

pub(super) fn scan(repository: &Repository, manifest: &Manifest, include_held: bool) -> Scan {
    let mut walk = Walk {
        root: &repository.root,
        manifest,
        include_held,
        present: Vec::new(),
        found: Scan {
            changes: Vec::new(),
            skipped: Vec::new(),
            complete: true,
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
    if walk.found.complete && !repository.is_linked_worktree() {
        walk.deletions();
    }
    let mut found = walk.found;
    found.changes.sort_by(|a, b| a.file.cmp(&b.file));
    found.skipped.sort();
    found
}
