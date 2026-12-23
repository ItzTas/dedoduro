use super::Repository;
use crate::atomic;
use crate::config::Dirs;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::PathBuf;

#[derive(Serialize, Deserialize)]
pub(super) struct Manifest {
    root: PathBuf,
    pub(super) files: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) held: BTreeMap<String, String>,
    #[serde(default)]
    gone: BTreeSet<String>,
}

impl Manifest {
    pub(super) fn never_synced(&self) -> bool {
        self.files.is_empty() && self.held.is_empty() && self.gone.is_empty()
    }

    pub(super) fn knows(&self, file: &str) -> bool {
        self.files.contains_key(file) || self.held.contains_key(file) || self.gone.contains(file)
    }

    pub(super) fn record(&mut self, file: String, hash: String) {
        self.forget(&file);
        self.files.insert(file, hash);
    }

    pub(super) fn hold(&mut self, file: String, hash: String) {
        self.held.insert(file, hash);
    }

    pub(super) fn release(&mut self, file: &str) {
        self.held.remove(file);
    }

    pub(super) fn delete(&mut self, file: String) {
        self.forget(&file);
        self.gone.insert(file);
    }

    pub(super) fn forget(&mut self, file: &str) {
        self.files.remove(file);
        self.held.remove(file);
        self.gone.remove(file);
    }
}

pub(super) fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn path_of(dirs: &Dirs, repository: &Repository) -> PathBuf {
    let digest = digest(repository.root.as_os_str().as_encoded_bytes());
    dirs.sync_dir().join(format!("{}.json", &digest[..16]))
}

pub(super) fn load(dirs: &Dirs, repository: &Repository) -> Manifest {
    let stored = fs::read_to_string(path_of(dirs, repository))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    stored.unwrap_or_else(|| Manifest {
        root: repository.root.clone(),
        files: BTreeMap::new(),
        held: BTreeMap::new(),
        gone: BTreeSet::new(),
    })
}

pub(super) fn save(dirs: &Dirs, repository: &Repository, manifest: &Manifest) -> io::Result<()> {
    let text = serde_json::to_string(manifest)?;
    atomic::write(&path_of(dirs, repository), text)
}
