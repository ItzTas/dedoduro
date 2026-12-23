use super::connect;
use crate::sync::{self, Folder, Report, Repository, Trigger};
use crate::{Context, Streams};
use anyhow::{Context as _, bail};
use std::io::{self, Write};
use std::path::PathBuf;

pub fn run(context: &Context, streams: &mut Streams, path: Option<PathBuf>) -> anyhow::Result<()> {
    let start = path.map_or_else(|| context.cwd.clone(), |path| context.cwd.join(path));
    let start = sync::normalize(&start);
    let repository = sync::repository_of(&start)
        .with_context(|| format!("no git repository holds {}", start.display()))?;
    require_documents(&repository)?;
    let connection = connect(context)?;
    let (report, sent) = sync::sync(&connection, context.dirs, &repository, Trigger::Command);
    let worth_printing = sent.is_ok() || report.confirmed() > 0 || !report.warnings.is_empty();
    if worth_printing {
        print(&report, &mut *streams.stdout)?;
    }
    Ok(sent?)
}

fn require_documents(repository: &Repository) -> anyhow::Result<()> {
    match repository.folder() {
        Folder::Present => Ok(()),
        Folder::Missing => bail!(
            "{} has no docs/superpowers/ folder",
            repository.root.display()
        ),
        Folder::Link(path) => bail!(
            "{} is a symbolic link, which is not followed",
            path.display()
        ),
        Folder::Unreadable(path) => bail!("{} cannot be read", path.display()),
    }
}

fn print(report: &Report, out: &mut dyn Write) -> io::Result<()> {
    if report.found_changes {
        writeln!(
            out,
            "{} added, {} updated, {} unchanged, {} moved, {} obsolete, {} frozen",
            report.added,
            report.updated,
            report.unchanged,
            report.moved,
            report.obsolete,
            report.frozen
        )?;
    } else {
        writeln!(out, "nothing to send")?;
    }
    for warning in &report.warnings {
        writeln!(out, "{warning}")?;
    }
    for (file, reason) in &report.skipped {
        writeln!(out, "{file}: {reason}")?;
    }
    Ok(())
}
