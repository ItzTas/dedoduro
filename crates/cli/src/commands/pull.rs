use super::connect;
use super::sync::{check_documents_folder, repository_at};
use crate::sync::{self, Pulled};
use crate::{Context, Streams};
use anyhow::{Context as _, bail};
use std::io::{self, Write};
use std::path::PathBuf;

pub fn run(
    context: &Context,
    streams: &mut Streams,
    path: Option<PathBuf>,
    force: bool,
) -> anyhow::Result<()> {
    let repository = repository_at(context, path)?;
    check_documents_folder(&repository)?;
    let connection = connect(context)?;
    let (pulled, saved) = sync::pull(&connection, context.dirs, &repository, force)?;
    print(&pulled, &mut *streams.stdout)?;
    saved.context("cannot save the manifest")?;
    if pulled.failed > 0 {
        bail!("some files could not be pulled");
    }
    Ok(())
}

fn print(pulled: &Pulled, out: &mut dyn Write) -> io::Result<()> {
    for note in &pulled.notes {
        writeln!(out, "{note}")?;
    }
    writeln!(
        out,
        "{} written, {} already there, {} kept",
        pulled.written, pulled.already_there, pulled.kept
    )
}
