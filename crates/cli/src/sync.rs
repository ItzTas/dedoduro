use crate::atomic;
use crate::client::{ClientError, Connection};
use crate::config::Dirs;
use crate::hook::Place;
use dedoduro_core::model::{MAX_SYNC_BATCH_BYTES, MAX_SYNC_CHANGES, MAX_SYNC_FILE_BYTES};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, DirEntry, File, TryLockError};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

const LOCK_WAIT: Duration = Duration::from_secs(30);
const LOCK_RETRY: Duration = Duration::from_millis(10);
const UNREADABLE: &str = "cannot be read";

pub struct Repository {
    pub root: PathBuf,
}

impl Repository {
    fn documents(&self) -> PathBuf {
        self.root.join("docs").join("superpowers")
    }

    pub fn has_documents(&self) -> bool {
        let is_folder =
            |path: PathBuf| fs::symlink_metadata(path).is_ok_and(|found| found.is_dir());
        is_folder(self.root.join("docs")) && is_folder(self.documents())
    }

    pub fn holds(&self, path: &Path) -> bool {
        let documents = self.documents();
        path != documents && path.starts_with(documents)
    }
}

pub fn repository_of(path: &Path) -> Option<Repository> {
    path.ancestors()
        .find(|folder| folder.join(".git").exists())
        .map(|root| Repository {
            root: root.to_path_buf(),
        })
}

pub fn normalize(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal
}

#[derive(Default, Serialize, Deserialize)]
pub struct Manifest {
    root: PathBuf,
    files: BTreeMap<String, String>,
}

impl Manifest {
    fn record(&mut self, file: String, hash: Option<String>) {
        match hash {
            Some(hash) => self.files.insert(file, hash),
            None => self.files.remove(&file),
        };
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn manifest_file(dirs: &Dirs, repository: &Repository) -> PathBuf {
    let digest = hex(&Sha256::digest(
        repository.root.as_os_str().as_encoded_bytes(),
    ));
    dirs.sync_dir().join(format!("{}.json", &digest[..16]))
}

fn load(dirs: &Dirs, repository: &Repository) -> Manifest {
    let stored = fs::read_to_string(manifest_file(dirs, repository))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    stored.unwrap_or_else(|| Manifest {
        root: repository.root.clone(),
        files: BTreeMap::new(),
    })
}

fn save(dirs: &Dirs, repository: &Repository, manifest: &Manifest) -> io::Result<()> {
    let text = serde_json::to_string(manifest)?;
    atomic::write(&manifest_file(dirs, repository), text)
}

fn pending_file(dirs: &Dirs) -> PathBuf {
    dirs.sync_dir().join("pending.json")
}

pub fn pending(dirs: &Dirs) -> Vec<PathBuf> {
    fs::read_to_string(pending_file(dirs))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn lock(dirs: &Dirs, deadline: Instant) -> io::Result<File> {
    fs::create_dir_all(dirs.sync_dir())?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dirs.sync_dir().join("pending.lock"))?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::Error(error)) => return Err(error),
            Err(TryLockError::WouldBlock) if Instant::now() >= deadline => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the list of pending repositories stayed locked",
                ));
            }
            Err(TryLockError::WouldBlock) => thread::sleep(LOCK_RETRY),
        }
    }
}

fn list_while_locked(dirs: &Dirs, root: &Path, unsent: bool) -> io::Result<()> {
    let mut roots = pending(dirs);
    let listed = roots.iter().any(|listed| listed == root);
    if listed == unsent {
        return Ok(());
    }
    if unsent {
        roots.push(root.to_path_buf());
        roots.sort();
    } else {
        roots.retain(|listed| listed != root);
    }
    atomic::write(&pending_file(dirs), serde_json::to_string(&roots)?)
}

pub fn mark_pending(dirs: &Dirs, root: &Path, deadline: Instant) -> io::Result<()> {
    let _lock = lock(dirs, deadline)?;
    list_while_locked(dirs, root, true)
}

fn settle(dirs: &Dirs, root: &Path, deadline: Instant) -> io::Result<()> {
    let _lock = lock(dirs, deadline)?;
    list_while_locked(dirs, root, false)
}

struct Content {
    body: String,
    hash: String,
}

struct LocalChange {
    file: String,
    content: Option<Content>,
}

impl LocalChange {
    fn hash(&self) -> Option<&String> {
        self.content.as_ref().map(|content| &content.hash)
    }

    fn payload(&self) -> Value {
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

struct Scan {
    changes: Vec<LocalChange>,
    skipped: Vec<(String, &'static str)>,
}

struct Walk<'a> {
    root: &'a Path,
    manifest: &'a Manifest,
    present: Vec<PathBuf>,
    complete: bool,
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
        self.complete = false;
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
                self.skip(&file, "a symbolic link");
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
            Ok(content) if self.manifest.files.get(name) == Some(&content.hash) => {}
            Ok(content) => self.found.changes.push(LocalChange {
                file: name.to_owned(),
                content: Some(content),
            }),
            Err(reason) => self.skip(&file, reason),
        }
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
    let hash = hex(&Sha256::digest(&bytes));
    let body = String::from_utf8(bytes).map_err(|_| "not utf-8")?;
    Ok(Content { body, hash })
}

fn scan(repository: &Repository, manifest: &Manifest) -> Scan {
    let mut walk = Walk {
        root: &repository.root,
        manifest,
        present: Vec::new(),
        complete: true,
        found: Scan {
            changes: Vec::new(),
            skipped: Vec::new(),
        },
    };
    if !repository.has_documents() {
        return walk.found;
    }
    walk.folder(&repository.documents());
    if walk.complete {
        walk.deletions();
    }
    let mut found = walk.found;
    found.changes.sort_by(|a, b| a.file.cmp(&b.file));
    found.skipped.sort();
    found
}

fn keeping_moves_together(changes: Vec<LocalChange>, manifest: &Manifest) -> Vec<Vec<LocalChange>> {
    let (deleted, mut present): (Vec<_>, Vec<_>) = changes
        .into_iter()
        .partition(|change| change.content.is_none());
    let mut groups = Vec::new();
    for gone in deleted {
        let hash = manifest.files.get(&gone.file);
        let arrived = present
            .iter()
            .position(|change| !manifest.files.contains_key(&change.file) && change.hash() == hash);
        let mut group = vec![gone];
        if let Some(index) = arrived {
            group.push(present.remove(index));
        }
        groups.push(group);
    }
    groups.extend(present.into_iter().map(|change| vec![change]));
    groups.sort_by(|a, b| {
        let first = |group: &[LocalChange]| group.iter().map(|change| change.file.clone()).min();
        first(a).cmp(&first(b))
    });
    groups
}

fn batches(changes: Vec<LocalChange>, manifest: &Manifest) -> Vec<Vec<LocalChange>> {
    let mut batches = Vec::new();
    let mut batch: Vec<LocalChange> = Vec::new();
    let mut bytes = 1;
    for group in keeping_moves_together(changes, manifest) {
        let size: usize = group
            .iter()
            .map(|change| change.payload().to_string().len() + 1)
            .sum();
        let full =
            batch.len() + group.len() > MAX_SYNC_CHANGES || bytes + size > MAX_SYNC_BATCH_BYTES;
        if full && !batch.is_empty() {
            batches.push(std::mem::take(&mut batch));
            bytes = 1;
        }
        bytes += size;
        batch.extend(group);
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

#[derive(Deserialize)]
struct Synced {
    outcomes: Vec<Outcome>,
}

#[derive(Deserialize)]
struct Outcome {
    path: String,
    name: String,
    #[serde(flatten)]
    result: Applied,
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum Applied {
    Added,
    Updated,
    Unchanged,
    Moved {
        from_path: String,
        from_name: String,
    },
    Obsolete,
    Frozen,
    Missing,
    Refused {
        reason: String,
    },
}

#[derive(Default)]
pub struct Report {
    pub found_changes: bool,
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub moved: usize,
    pub obsolete: usize,
    pub frozen: usize,
    pub warnings: Vec<String>,
    pub skipped: Vec<(String, &'static str)>,
    refused: Vec<(String, Option<String>)>,
}

impl Report {
    fn apply(&mut self, outcome: Outcome, batch: &[LocalChange], manifest: &mut Manifest) {
        let file = format!("{}{}", outcome.path, outcome.name);
        let Some(sent) = batch.iter().find(|change| change.file == file) else {
            return;
        };
        let hash = sent.hash().cloned();
        match outcome.result {
            Applied::Added => self.added += 1,
            Applied::Updated => self.updated += 1,
            Applied::Unchanged => self.unchanged += 1,
            Applied::Moved {
                from_path,
                from_name,
            } => {
                self.moved += 1;
                manifest.files.remove(&format!("{from_path}{from_name}"));
            }
            Applied::Obsolete => self.obsolete += 1,
            Applied::Frozen => {
                self.frozen += 1;
                self.warnings.push(format!(
                    "{file}: the diary's copy is frozen; this change was not saved"
                ));
            }
            Applied::Missing => {}
            Applied::Refused { reason } => {
                self.warnings.push(format!("{file}: {reason}"));
                self.refused.push((file, hash));
                return;
            }
        }
        manifest.record(file, hash);
    }

    fn leaves_unsent(&self, scan: &Scan) -> bool {
        scan.changes.iter().any(|change| {
            !self
                .refused
                .iter()
                .any(|(file, hash)| *file == change.file && hash.as_ref() == change.hash())
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SendError {
    #[error("{0}")]
    NoProject(String),
    #[error("{0}")]
    Offline(String),
}

impl From<ClientError> for SendError {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Refused {
                status: 409 | 422,
                message,
            } => Self::NoProject(message),
            other => Self::Offline(other.to_string()),
        }
    }
}

struct Sender<'a> {
    connection: &'a Connection,
    place: Place,
    deadline: Option<Instant>,
}

impl Sender<'_> {
    fn post(&self, batch: &[LocalChange]) -> Result<Synced, SendError> {
        let mut body = Map::new();
        let changes = batch.iter().map(LocalChange::payload).collect();
        body.insert("changes".into(), Value::Array(changes));
        self.place.describe(&mut body);
        let body = Value::Object(body);
        let segments = ["api", "v1", "sync"];
        let client = &self.connection.client;
        let reply = match self.deadline {
            None => client.post(&segments, &body)?,
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(SendError::Offline("the time ran out".to_owned()));
                }
                client.post_within(&segments, &body, left)?
            }
        };
        Ok(reply.json()?)
    }
}

fn send(
    sender: &Sender,
    dirs: &Dirs,
    repository: &Repository,
    changes: Vec<LocalChange>,
    manifest: &mut Manifest,
) -> Result<Report, SendError> {
    let mut report = Report {
        found_changes: !changes.is_empty(),
        ..Report::default()
    };
    if changes.is_empty() {
        return Ok(report);
    }
    if manifest.files.is_empty() {
        sender.post(&[])?;
    }
    for batch in batches(changes, manifest) {
        for outcome in sender.post(&batch)?.outcomes {
            report.apply(outcome, &batch, manifest);
        }
        save(dirs, repository, manifest)
            .map_err(|error| SendError::Offline(format!("cannot save the manifest: {error}")))?;
    }
    Ok(report)
}

fn conclude(
    dirs: &Dirs,
    repository: &Repository,
    manifest: &Manifest,
    report: &Report,
    deadline: Instant,
) -> io::Result<()> {
    let _lock = lock(dirs, deadline)?;
    let unsent = report.leaves_unsent(&scan(repository, manifest));
    list_while_locked(dirs, &repository.root, unsent)
}

pub fn sync(
    connection: &Connection,
    dirs: &Dirs,
    repository: &Repository,
    deadline: Option<Instant>,
) -> Result<Report, SendError> {
    let mut manifest = load(dirs, repository);
    let found = scan(repository, &manifest);
    let changed = !found.changes.is_empty();
    let sender = Sender {
        connection,
        place: Place::of(&repository.root, &dirs.home),
        deadline,
    };
    let sent = send(&sender, dirs, repository, found.changes, &mut manifest);
    let locked_by = deadline.unwrap_or_else(|| Instant::now() + LOCK_WAIT);
    let listed = match &sent {
        Ok(report) => conclude(dirs, repository, &manifest, report, locked_by),
        Err(SendError::NoProject(_)) => settle(dirs, &repository.root, locked_by),
        Err(SendError::Offline(_)) if changed => mark_pending(dirs, &repository.root, locked_by),
        Err(SendError::Offline(_)) => Ok(()),
    };
    let mut report = sent?;
    report.skipped = found.skipped;
    if let Err(error) = listed {
        report
            .warnings
            .push(format!("cannot update the pending list: {error}"));
    }
    Ok(report)
}
