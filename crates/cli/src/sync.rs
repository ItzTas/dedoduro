mod manifest;
mod pending;
mod scan;
mod send;

use crate::client::Connection;
use crate::config::Dirs;
use crate::hook::{self, Place};
use manifest::Manifest;
use scan::scan;
use send::Sender;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

pub use pending::{mark_pending, pending};
pub use send::{Report, SendError};

const MAX_SYNC_CHANGES: usize = 100;
const MAX_SYNC_FILE_BYTES: usize = 1024 * 1024;
const MAX_SYNC_BATCH_BYTES: usize = 4 * 1024 * 1024;
const LOCK_WAIT: Duration = Duration::from_secs(30);

pub struct Repository {
    pub root: PathBuf,
}

pub enum Folder {
    Present,
    Missing,
    Link(PathBuf),
    Unreadable(PathBuf),
}

#[derive(Clone, Copy)]
pub enum Trigger {
    Stop { deadline: Instant },
    Command,
}

impl Repository {
    fn documents(&self) -> PathBuf {
        self.root.join("docs").join("superpowers")
    }

    pub fn folder(&self) -> Folder {
        for path in [self.root.join("docs"), self.documents()] {
            match fs::symlink_metadata(&path) {
                Ok(found) if found.is_dir() => {}
                Ok(found) if found.is_symlink() => return Folder::Link(path),
                Ok(_) => return Folder::Missing,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Folder::Missing,
                Err(_) => return Folder::Unreadable(path),
            }
        }
        Folder::Present
    }

    pub fn has_documents(&self) -> bool {
        matches!(self.folder(), Folder::Present)
    }

    pub fn holds(&self, path: &Path) -> bool {
        let documents = self.documents();
        path != documents && path.starts_with(documents)
    }

    fn is_linked_worktree(&self) -> bool {
        let dot_git = self.root.join(".git");
        dot_git.is_file()
            && hook::gitdir(&dot_git).is_some_and(|gitdir| {
                gitdir.parent().and_then(Path::file_name) == Some(OsStr::new("worktrees"))
            })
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

fn conclude(
    dirs: &Dirs,
    repository: &Repository,
    manifest: &Manifest,
    report: &Report,
    deadline: Instant,
) -> io::Result<()> {
    pending::update(dirs, &repository.root, deadline, || {
        let rescan = scan(repository, manifest, false);
        let unsent = report.leaves_unsent(&rescan.changes);
        (unsent || rescan.complete).then_some(unsent)
    })
}

fn finish_first_sync(
    dirs: &Dirs,
    repository: &Repository,
    manifest: &mut Manifest,
) -> io::Result<()> {
    if !manifest.seeding {
        return Ok(());
    }
    manifest.seeding = false;
    if manifest.never_synced() {
        return Ok(());
    }
    manifest::save(dirs, repository, manifest)
}

pub fn sync(
    connection: &Connection,
    dirs: &Dirs,
    repository: &Repository,
    trigger: Trigger,
) -> (Report, Result<(), SendError>) {
    let mut manifest = manifest::load(dirs, repository);
    let (deadline, from_stop) = match trigger {
        Trigger::Stop { deadline } => (Some(deadline), true),
        Trigger::Command => (None, false),
    };
    manifest.seeding |= from_stop && manifest.never_synced();
    let found = scan(repository, &manifest, !from_stop);
    let changed = !found.changes.is_empty();
    let mut report = Report::new(changed, found.skipped);
    let sender = Sender {
        connection,
        place: Place::of(&repository.root, &dirs.home),
        deadline,
        keep_existing: from_stop && manifest.seeding,
    };
    let sent = send::send(
        &sender,
        dirs,
        repository,
        found.changes,
        &mut manifest,
        &mut report,
    );
    if sent.is_ok()
        && found.complete
        && let Err(error) = finish_first_sync(dirs, repository, &mut manifest)
    {
        report
            .warnings
            .push(format!("cannot save the manifest: {error}"));
    }
    let locked_by = deadline.unwrap_or_else(|| Instant::now() + LOCK_WAIT);
    let listed = match &sent {
        Ok(()) => conclude(dirs, repository, &manifest, &report, locked_by),
        Err(SendError::NoProject(_)) => pending::settle(dirs, &repository.root, locked_by),
        Err(SendError::Offline(_)) if changed => mark_pending(dirs, &repository.root, locked_by),
        Err(SendError::Offline(_)) => Ok(()),
    };
    if let Err(error) = listed {
        report
            .warnings
            .push(format!("cannot update the pending list: {error}"));
    }
    (report, sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dedoduro_core::model;

    #[test]
    fn limits_match_the_server() {
        assert_eq!(MAX_SYNC_CHANGES, model::MAX_SYNC_CHANGES);
        assert_eq!(MAX_SYNC_FILE_BYTES, model::MAX_SYNC_FILE_BYTES);
    }
}
