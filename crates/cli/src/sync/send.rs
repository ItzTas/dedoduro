use super::manifest::{self, Accepted, Manifest};
use super::scan::LocalChange;
use super::{MAX_SYNC_BATCH_BYTES, MAX_SYNC_CHANGES, Repository};
use crate::client::{ClientError, Connection};
use crate::config::Dirs;
use crate::hook::Place;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::time::Instant;

fn keeping_moves_together(changes: Vec<LocalChange>, manifest: &Manifest) -> Vec<Vec<LocalChange>> {
    let (deleted, mut present): (Vec<_>, Vec<_>) = changes
        .into_iter()
        .partition(|change| change.content.is_none());
    let mut groups = Vec::new();
    for gone in deleted {
        let hash = manifest.hash_of(&gone.file);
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
    redacted: Vec<String>,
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
    Kept,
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
    pub obsolete: Vec<String>,
    pub frozen: usize,
    pub warnings: Vec<String>,
    pub skipped: Vec<(String, &'static str)>,
}

impl Report {
    pub(super) fn new(found_changes: bool, skipped: Vec<(String, &'static str)>) -> Self {
        Self {
            found_changes,
            skipped,
            ..Self::default()
        }
    }

    pub fn confirmed(&self) -> usize {
        self.added + self.updated + self.unchanged + self.moved + self.obsolete.len() + self.frozen
    }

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
                manifest.forget(&format!("{from_path}{from_name}"));
            }
            Applied::Obsolete => self.obsolete.push(file.clone()),
            Applied::Frozen => {
                self.frozen += 1;
                self.warnings.push(format!(
                    "{file}: the diary's copy is frozen; this change was not saved"
                ));
                if let Some(hash) = hash {
                    manifest.hold(file, hash);
                    return;
                }
            }
            Applied::Missing => {
                manifest.forget(&file);
                return;
            }
            Applied::Kept => {
                self.warnings.push(format!(
                    "{file}: the diary has another version; run dedo sync to send this one"
                ));
                hold_present(manifest, file, hash);
                return;
            }
            Applied::Refused { reason } => {
                self.warnings.push(format!("{file}: {reason}"));
                hold_present(manifest, file, hash);
                return;
            }
        }
        match hash {
            Some(hash) => {
                let redacted = !outcome.redacted.is_empty();
                manifest.record(file, Accepted { hash, redacted });
            }
            None => manifest.delete(file),
        }
    }
}

fn hold_present(manifest: &mut Manifest, file: String, hash: Option<String>) {
    if let Some(hash) = hash {
        manifest.hold(file, hash);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SendError {
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    Offline(String),
}

impl From<ClientError> for SendError {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Refused {
                status: 409 | 422,
                message,
                ..
            } => Self::Refused(message),
            other => Self::Offline(other.to_string()),
        }
    }
}

pub(super) struct Sender<'a> {
    pub(super) connection: &'a Connection,
    pub(super) place: Place,
    pub(super) deadline: Option<Instant>,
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

pub(super) fn send(
    sender: &Sender,
    dirs: &Dirs,
    repository: &Repository,
    changes: Vec<LocalChange>,
    manifest: &mut Manifest,
    report: &mut Report,
) -> Result<(), SendError> {
    if changes.is_empty() {
        return Ok(());
    }
    if manifest.never_synced() {
        sender.post(&[])?;
    }
    for batch in batches(changes, manifest) {
        for outcome in sender.post(&batch)?.outcomes {
            report.apply(outcome, &batch, manifest);
        }
        manifest::save(dirs, repository, manifest)
            .map_err(|error| SendError::Offline(format!("cannot save the manifest: {error}")))?;
    }
    Ok(())
}
