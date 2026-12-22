use super::connect;
use crate::sync::{self, Report, Repository};
use crate::{Context, Streams};
use anyhow::{Context as _, bail};
use std::io::{self, Write};
use std::path::PathBuf;

pub fn run(context: &Context, streams: &mut Streams, path: Option<PathBuf>) -> anyhow::Result<()> {
    let start = path.map_or_else(|| context.cwd.clone(), |path| context.cwd.join(path));
    let start = sync::normalize(&start);
    let repository = sync::repository_of(&start)
        .with_context(|| format!("no git repository holds {}", start.display()))?;
    if !repository.has_documents() {
        bail!(
            "{} has no docs/superpowers/ folder",
            repository.root.display()
        );
    }
    let report = send(context, &repository)?;
    print(&report, &mut *streams.stdout)?;
    Ok(())
}

fn send(context: &Context, repository: &Repository) -> anyhow::Result<Report> {
    let connection = connect(context)?;
    Ok(sync::sync(&connection, context.dirs, repository, None)?)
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
