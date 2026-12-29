use super::github::{Change, GitHubError, Head};
use super::markdown;
use super::seal::SealError;
use super::{Archive, Pushed, RunError, causes};
use crate::storage::{Storage, StorageError};
use dedoduro_core::archive::{self, Attachment, Group, PushedFile};
use dedoduro_core::clock::Clock;
use dedoduro_core::files::object_key;
use dedoduro_core::ids::VersionId;
use sea_orm::DatabaseConnection;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::mem;
use time::OffsetDateTime;
use uuid::Uuid;

const COMMIT_FILES: usize = 100;

#[derive(Default)]
struct Batch {
    changes: Vec<Change>,
    saved: Vec<PushedFile>,
    removed: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bucket {
    Unchecked,
    Listed,
    Failed,
}

struct Run<'a> {
    archive: &'a Archive,
    db: &'a DatabaseConnection,
    storage: Option<&'a Storage>,
    due: OffsetDateTime,
    clock: &'a Clock,
    head: Head,
    tree: BTreeMap<String, String>,
    saved: HashMap<String, PushedFile>,
    standing: HashMap<String, String>,
    current: HashSet<String>,
    batch: Batch,
    pushed: Pushed,
    uploaded: bool,
    upload_failed: bool,
    deferred: Option<RunError>,
}

pub(super) async fn push(
    archive: &Archive,
    db: &DatabaseConnection,
    storage: Option<&Storage>,
    due: OffsetDateTime,
    clock: &Clock,
) -> Result<Pushed, RunError> {
    let head = archive.github.head().await?;
    let tree = archive.github.files(&head).await?;
    let run = Run {
        archive,
        db,
        storage,
        due,
        clock,
        head,
        tree,
        saved: archive::pushed_files(db).await?,
        standing: HashMap::new(),
        current: HashSet::new(),
        batch: Batch::default(),
        pushed: Pushed::default(),
        uploaded: false,
        upload_failed: false,
        deferred: None,
    };
    run.finish().await
}

impl Run<'_> {
    async fn finish(mut self) -> Result<Pushed, RunError> {
        let Err(error) = self.everything().await else {
            return self.deferred.map_or(Ok(self.pushed), Err);
        };
        if !self.uploaded {
            return Err(error);
        }
        let RunError::GitHub(GitHubError::RateLimited { wait }) = error else {
            return Err(self.commit_before(error).await);
        };
        self.pushed.wait = Some(wait);
        if !self.upload_failed {
            return Ok(self.pushed);
        }
        match self.commit().await {
            Ok(()) => {}
            Err(RunError::GitHub(GitHubError::RateLimited { wait: again })) => {
                self.pushed.wait = Some(wait.max(again));
            }
            Err(error) => return Err(error),
        }
        Ok(self.pushed)
    }

    async fn commit_before(&mut self, error: RunError) -> RunError {
        if !self.upload_failed {
            return error;
        }
        if let Err(again) = self.commit().await {
            tracing::warn!(
                error = %causes(&again, self.storage),
                "cannot commit what was uploaded before the failure"
            );
        }
        error
    }

    async fn everything(&mut self) -> Result<(), RunError> {
        self.months().await?;
        self.attachments().await?;
        self.removals().await?;
        self.commit().await?;
        self.count_unknown();
        Ok(())
    }

    async fn months(&mut self) -> Result<(), RunError> {
        for group in archive::groups(self.db).await? {
            let records = archive::records(self.db, group).await?;
            if records.is_empty() {
                continue;
            }
            let path = self.archive.keys.records_path(group);
            let subject = records_subject(group);
            self.standing.insert(subject.clone(), path.clone());
            let keys = self.archive.keys.clone();
            let (text, hash) = tokio::task::spawn_blocking(move || {
                let text = markdown::render(group, &records)?;
                let hash = keys.content_hash(text.as_bytes());
                Ok::<_, serde_json::Error>((text, hash))
            })
            .await??;
            if !self.wanted(&path, &hash) {
                self.current.insert(subject);
                continue;
            }
            match self.upload(path, subject, text.into_bytes(), hash).await {
                Err(RunError::Seal(SealError::TooLarge)) => {
                    tracing::warn!(month = %group.month, "a month is too large to encrypt");
                    self.deferred
                        .get_or_insert(RunError::TooLarge { month: group.month });
                }
                Err(RunError::GitHub(GitHubError::FileRefused { status })) => {
                    tracing::warn!(month = %group.month, status, "GitHub refused the file of a month");
                    self.deferred.get_or_insert(RunError::MonthRefused {
                        month: group.month,
                        status,
                    });
                }
                other => other?,
            }
        }
        Ok(())
    }

    async fn attachments(&mut self) -> Result<(), RunError> {
        let mut bucket = Bucket::Unchecked;
        for attachment in archive::attachments(self.db).await? {
            let path = self.archive.keys.file_path(attachment.version);
            let version = Uuid::from(attachment.version);
            let subject = format!("files/{version}");
            self.standing.insert(subject.clone(), path.clone());
            let hash = self.archive.keys.content_hash(version.as_bytes());
            if !self.wanted(&path, &hash) {
                self.current.insert(subject);
                continue;
            }
            if attachment.bytes > self.archive.max_attachment_bytes {
                self.skip(attachment, "it is above max_attachment_bytes");
                continue;
            }
            let Some(storage) = self.storage else {
                self.skip(attachment, "there is no [storage]");
                continue;
            };
            if bucket == Bucket::Failed {
                continue;
            }
            let key = object_key(attachment.record, attachment.version);
            let error = match read(storage, &key).await {
                Ok(bytes) => {
                    let sent = self.upload(path, subject, bytes, hash).await;
                    self.defer_refused(attachment.version, sent)?;
                    continue;
                }
                Err(error) => error,
            };
            match missing_object(storage, &mut bucket, error).await {
                Ok(()) => self.skip(attachment, "the bucket does not have it"),
                Err(error) => {
                    tracing::warn!(
                        error = %causes(&error, Some(storage)),
                        %version,
                        "cannot read an attachment from the bucket"
                    );
                    bucket = Bucket::Failed;
                    self.deferred.get_or_insert(error.into());
                }
            }
        }
        Ok(())
    }

    fn defer_refused(
        &mut self,
        version: VersionId,
        sent: Result<(), RunError>,
    ) -> Result<(), RunError> {
        match sent {
            Err(RunError::Seal(SealError::TooLarge)) => {
                tracing::warn!(%version, "an attachment is too large to encrypt");
                self.deferred
                    .get_or_insert(RunError::AttachmentTooLarge { version });
            }
            Err(RunError::GitHub(GitHubError::FileRefused { status })) => {
                tracing::warn!(%version, status, "GitHub refused the file of an attachment");
                self.deferred
                    .get_or_insert(RunError::AttachmentRefused { version, status });
            }
            other => other?,
        }
        Ok(())
    }

    async fn removals(&mut self) -> Result<(), RunError> {
        let mut removed: Vec<String> = self
            .saved
            .values()
            .filter(|file| self.replaced_or_gone(file))
            .map(|file| file.path.clone())
            .collect();
        removed.sort();
        for path in removed {
            if self.tree.contains_key(&path) {
                self.batch.changes.push(Change {
                    path: path.clone(),
                    blob: None,
                });
            }
            self.batch.removed.push(path);
            self.commit_when_full().await?;
        }
        Ok(())
    }

    fn count_unknown(&mut self) {
        let standing: HashSet<&String> = self.standing.values().collect();
        self.pushed.unknown = self
            .tree
            .keys()
            .filter(|path| !standing.contains(path) && !self.saved.contains_key(*path))
            .count();
        if self.pushed.unknown > 0 {
            tracing::warn!(
                files = self.pushed.unknown,
                "the repository holds files that the server does not know"
            );
        }
    }

    fn wanted(&self, path: &str, hash: &[u8]) -> bool {
        self.saved.get(path).is_none_or(|saved| {
            saved.content_hash != hash || self.tree.get(path) != Some(&saved.blob)
        })
    }

    fn replaced_or_gone(&self, file: &PushedFile) -> bool {
        self.standing
            .get(&file.subject)
            .is_none_or(|path| *path != file.path && self.current.contains(&file.subject))
    }

    fn skip(&mut self, attachment: Attachment, reason: &str) {
        tracing::warn!(version = %attachment.version, reason, "an attachment is left out of the archive");
        self.pushed.skipped += 1;
    }

    async fn upload(
        &mut self,
        path: String,
        subject: String,
        plain: impl AsRef<[u8]> + Send + 'static,
        hash: Vec<u8>,
    ) -> Result<(), RunError> {
        let keys = self.archive.keys.clone();
        let limit = self.archive.seal_limit;
        let sealing =
            tokio::task::spawn_blocking(move || keys.seal_up_to(plain.as_ref(), limit)).await;
        let sealed = match sealing {
            Ok(Ok(sealed)) => sealed,
            Ok(Err(SealError::TooLarge)) => return Err(SealError::TooLarge.into()),
            Ok(Err(error)) => return Err(self.failed_upload(error)),
            Err(error) => return Err(self.failed_upload(error)),
        };
        let blob = match self.archive.github.put(&sealed).await {
            Ok(blob) => blob,
            Err(error @ GitHubError::FileRefused { .. }) => return Err(error.into()),
            Err(error) => return Err(self.failed_upload(error)),
        };
        self.uploaded = true;
        self.current.insert(subject.clone());
        self.batch.changes.push(Change {
            path: path.clone(),
            blob: Some(blob.clone()),
        });
        self.batch.saved.push(PushedFile {
            path,
            subject,
            content_hash: hash,
            blob,
        });
        self.commit_when_full().await
    }

    fn failed_upload(&mut self, error: impl Into<RunError>) -> RunError {
        self.upload_failed = true;
        error.into()
    }

    async fn commit_when_full(&mut self) -> Result<(), RunError> {
        if self.batch.changes.len() < COMMIT_FILES {
            return Ok(());
        }
        self.commit().await
    }

    async fn commit(&mut self) -> Result<(), RunError> {
        let batch = mem::take(&mut self.batch);
        if batch.changes.is_empty() && batch.removed.is_empty() {
            return Ok(());
        }
        let mut commit = None;
        if !batch.changes.is_empty() {
            self.head = self
                .archive
                .github
                .commit(&self.head, &batch.changes, self.due)
                .await?;
            let deleted = batch.changes.iter().filter(|change| change.blob.is_none());
            let deleted = deleted.count();
            self.pushed.removed += deleted;
            self.pushed.files += batch.changes.len() - deleted;
            self.pushed.commits += 1;
            commit = Some(self.head.commit.as_str());
        }
        let now = (self.clock)();
        archive::save_push(self.db, commit, &batch.saved, &batch.removed, now).await?;
        Ok(())
    }
}

fn records_subject(group: Group) -> String {
    let project = group
        .project
        .map_or_else(|| "none".to_owned(), |project| project.to_string());
    format!("records/{project}/{}", group.month)
}

async fn missing_object(
    storage: &Storage,
    bucket: &mut Bucket,
    error: StorageError,
) -> Result<(), StorageError> {
    if !matches!(
        error,
        StorageError::Backend(object_store::Error::NotFound { .. })
    ) {
        return Err(error);
    }
    if *bucket == Bucket::Unchecked {
        storage.reachable().await?;
        *bucket = Bucket::Listed;
    }
    Ok(())
}

async fn read(
    storage: &Storage,
    key: &str,
) -> Result<impl AsRef<[u8]> + Send + use<> + 'static, StorageError> {
    Ok(storage.get(key).await?.bytes().await?)
}
