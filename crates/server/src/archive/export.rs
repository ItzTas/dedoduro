use super::Archive;
use super::github::{GitHubError, is_object_id};
use super::markdown::{self, MarkdownError};
use super::seal::{Keys, SealError};
use dedoduro_core::archive::{ArchivedRecord, ArchivedVersion, Group};
use dedoduro_core::files::{lower_hex, object_key};
use dedoduro_core::ids::VersionId;
use dedoduro_core::kinds::FileData;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use thiserror::Error;
use tokio::task::{JoinError, spawn_blocking};
use uuid::Uuid;

const FOLDER_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;
const LONGEST_NAME: usize = 255;

#[derive(Debug, Clone)]
pub struct CommitId(String);

#[derive(Debug, Error)]
#[error("a commit is given by its full id, 40 or 64 hexadecimal digits")]
pub struct CommitIdError;

impl FromStr for CommitId {
    type Err = CommitIdError;

    fn from_str(id: &str) -> Result<Self, Self::Err> {
        if !is_object_id(id) {
            return Err(CommitIdError);
        }
        Ok(Self(id.to_owned()))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Exported {
    pub records: usize,
    pub months: usize,
    pub attachments: usize,
    pub missing: usize,
    pub refused: usize,
}

#[derive(Debug, Error)]
pub enum ExportError {
    #[error("the folder is not empty")]
    Occupied,
    #[error("cannot use the folder {path}")]
    Folder { path: PathBuf, source: io::Error },
    #[error("cannot write {path}")]
    Write { path: PathBuf, source: io::Error },
    #[error(transparent)]
    GitHub(#[from] GitHubError),
    #[error("the writing of a file stopped")]
    Task(#[from] JoinError),
}

#[derive(Debug, Error)]
pub enum Refusal {
    #[error(transparent)]
    Sealed(#[from] SealError),
    #[error("it is not UTF-8 text")]
    Text,
    #[error(transparent)]
    Markdown(#[from] MarkdownError),
    #[error("its name does not match the records it holds")]
    Moved,
    #[error("no record read names it")]
    Unnamed,
    #[error("its content is not the one its record gives")]
    Changed,
}

#[derive(Debug)]
pub struct Refused {
    pub path: String,
    pub reason: Refusal,
}

struct Attachment {
    version: VersionId,
    name: String,
    sha256: String,
}

struct Month {
    records: usize,
    attachments: Vec<(String, Attachment)>,
}

impl Archive {
    pub async fn export(
        &self,
        folder: &Path,
        commit: Option<&CommitId>,
        mut report: impl FnMut(&Refused),
    ) -> Result<Exported, ExportError> {
        let root: Arc<Path> = folder.into();
        let checked = root.clone();
        spawn_blocking(move || absent_or_empty(&checked)).await??;
        let head = match commit {
            Some(CommitId(commit)) => self.github.at(commit).await?,
            None => self.github.head().await?,
        };
        let files = self.github.files(&head).await?;
        let made = root.clone();
        spawn_blocking(move || private_folder(&made)).await??;

        let mut exported = Exported::default();
        let mut refuse = |exported: &mut Exported, path: &str, reason: Refusal| {
            exported.refused += 1;
            report(&Refused {
                path: path.to_owned(),
                reason,
            });
        };
        let mut attachments = HashMap::new();
        let records = files
            .iter()
            .filter(|(path, _)| path.starts_with("records/"));
        for (path, blob) in records {
            let sealed = self.github.read(blob).await?;
            let (keys, root, named) = (self.keys.clone(), root.clone(), path.clone());
            let written =
                spawn_blocking(move || write_month(&keys, &root, &named, &sealed)).await?;
            match written? {
                Ok(month) => {
                    exported.months += 1;
                    exported.records += month.records;
                    attachments.extend(month.attachments);
                }
                Err(reason) => refuse(&mut exported, path, reason),
            }
        }
        let others = files.iter().filter(|(path, _)| path.starts_with("files/"));
        for (path, blob) in others {
            let Some(attachment) = attachments.remove(path) else {
                refuse(&mut exported, path, Refusal::Unnamed);
                continue;
            };
            let sealed = self.github.read(blob).await?;
            let (keys, root) = (self.keys.clone(), root.clone());
            let written =
                spawn_blocking(move || write_attachment(&keys, &root, attachment, &sealed)).await?;
            match written? {
                Ok(()) => exported.attachments += 1,
                Err(reason) => refuse(&mut exported, path, reason),
            }
        }
        exported.missing = attachments.len();
        Ok(exported)
    }
}

fn absent_or_empty(folder: &Path) -> Result<(), ExportError> {
    let unusable = |source| ExportError::Folder {
        path: folder.to_owned(),
        source,
    };
    let mut entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(unusable(error)),
    };
    match entries.next() {
        None => Ok(()),
        Some(Ok(_)) => Err(ExportError::Occupied),
        Some(Err(error)) => Err(unusable(error)),
    }
}

fn private_folder(folder: &Path) -> Result<(), ExportError> {
    let made = match DirBuilder::new().mode(FOLDER_MODE).create(folder) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        other => other,
    };
    made.and_then(|()| fs::set_permissions(folder, Permissions::from_mode(FOLDER_MODE)))
        .map_err(|source| ExportError::Folder {
            path: folder.to_owned(),
            source,
        })
}

fn write_new(path: &Path, content: &[u8]) -> Result<(), ExportError> {
    let write = || {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .open(path)?;
        file.set_permissions(Permissions::from_mode(FILE_MODE))?;
        file.write_all(content)
    };
    write().map_err(|source| ExportError::Write {
        path: path.to_owned(),
        source,
    })
}

fn open_month(
    keys: &Keys,
    path: &str,
    sealed: &[u8],
) -> Result<(Group, Vec<ArchivedRecord>, String), Refusal> {
    let text = String::from_utf8(keys.open(sealed)?).map_err(|_| Refusal::Text)?;
    let (group, records) = markdown::parse(&text)?;
    if keys.records_path(group) != path {
        return Err(Refusal::Moved);
    }
    Ok((group, records, text))
}

fn write_month(
    keys: &Keys,
    root: &Path,
    path: &str,
    sealed: &[u8],
) -> Result<Result<Month, Refusal>, ExportError> {
    let (group, records, text) = match open_month(keys, path, sealed) {
        Ok(opened) => opened,
        Err(reason) => return Ok(Err(reason)),
    };
    let project = group.project.map_or_else(
        || "no-project".to_owned(),
        |project| Uuid::from(project).to_string(),
    );
    let folder = root.join(project);
    private_folder(&folder)?;
    write_new(&folder.join(format!("{}.md", group.month)), text.as_bytes())?;
    let attachments = records
        .iter()
        .filter(|record| record.kind == "file")
        .flat_map(|record| &record.versions)
        .filter_map(|version| own_attachment(keys, version))
        .collect();
    Ok(Ok(Month {
        records: records.len(),
        attachments,
    }))
}

fn own_attachment(keys: &Keys, version: &ArchivedVersion) -> Option<(String, Attachment)> {
    let data = FileData::deserialize(&version.data).ok()?;
    if data.key != object_key(version.record_id, version.id) {
        return None;
    }
    let attachment = Attachment {
        version: version.id,
        name: file_name(version.name.as_deref()).to_owned(),
        sha256: data.sha256,
    };
    Some((keys.file_path(version.id), attachment))
}

fn write_attachment(
    keys: &Keys,
    root: &Path,
    attachment: Attachment,
    sealed: &[u8],
) -> Result<Result<(), Refusal>, ExportError> {
    let plain = match keys.open(sealed) {
        Ok(plain) => plain,
        Err(error) => return Ok(Err(error.into())),
    };
    if lower_hex(Sha256::digest(&plain)) != attachment.sha256 {
        return Ok(Err(Refusal::Changed));
    }
    let files = root.join("files");
    let folder = files.join(Uuid::from(attachment.version).to_string());
    private_folder(&files)?;
    private_folder(&folder)?;
    write_new(&folder.join(attachment.name), &plain)?;
    Ok(Ok(()))
}

fn file_name(name: Option<&str>) -> &str {
    name.filter(|name| {
        let mut parts = Path::new(name).components();
        let single = matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(part)), None) if part == *name
        );
        single && name.len() <= LONGEST_NAME && !name.contains('\0')
    })
    .unwrap_or("file")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_name_a_file_can_have_is_kept() {
        for name in [
            "photo.png",
            "..hidden",
            "a b",
            "\u{e9}.txt",
            &"n".repeat(255),
        ] {
            assert_eq!(file_name(Some(name)), name);
        }
        for name in ["", ".", "..", "../x", "/etc/x", "a/b", "a/", "./a", "a\0b"] {
            assert_eq!(file_name(Some(name)), "file", "{name:?}");
        }
        assert_eq!(file_name(Some(&"n".repeat(256))), "file");
        assert_eq!(file_name(None), "file");
    }
}
