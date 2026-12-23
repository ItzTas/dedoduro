use crate::atomic;
use crate::config::Dirs;
use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

const LOCK_RETRY: Duration = Duration::from_millis(10);

fn list_file(dirs: &Dirs) -> PathBuf {
    dirs.sync_dir().join("pending.json")
}

pub fn pending(dirs: &Dirs) -> Vec<PathBuf> {
    fs::read_to_string(list_file(dirs))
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

pub(super) fn update(
    dirs: &Dirs,
    root: &Path,
    deadline: Instant,
    unsent: impl FnOnce() -> Option<bool>,
) -> io::Result<()> {
    let _lock = lock(dirs, deadline)?;
    let Some(unsent) = unsent() else {
        return Ok(());
    };
    let mut roots = pending(dirs);
    if roots.iter().any(|listed| listed == root) == unsent {
        return Ok(());
    }
    if unsent {
        roots.push(root.to_path_buf());
        roots.sort();
    } else {
        roots.retain(|listed| listed != root);
    }
    atomic::write(&list_file(dirs), serde_json::to_string(&roots)?)
}

pub fn mark_pending(dirs: &Dirs, root: &Path, deadline: Instant) -> io::Result<()> {
    update(dirs, root, deadline, || Some(true))
}

pub(super) fn settle(dirs: &Dirs, root: &Path, deadline: Instant) -> io::Result<()> {
    update(dirs, root, deadline, || Some(false))
}
