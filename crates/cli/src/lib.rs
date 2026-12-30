mod args;
mod atomic;
mod client;
mod commands;
mod config;
mod hook;
mod keyring;
mod notify;
mod opener;
mod render;
mod runbook;
mod sync;
mod terminal;
pub mod test_runs;

use args::{Cli, Command};
use clap::Parser;
use std::io::{BufRead, Write};
use std::path::PathBuf;

pub use config::{Dirs, Urgency};
pub use keyring::{MemoryStore, SharedStore, StoreError, SystemKeyring, Token, TokenStore};
pub use notify::{
    Desktop, DesktopError, NotifySend, Scheduled, Services, SystemClock, SystemSystemctl,
    Systemctl, SystemdTimers, TimerError, Timers, WallClock,
};
pub use opener::{Opener, XdgOpen};
pub use terminal::Terminal;

pub struct Context<'a> {
    pub dirs: &'a Dirs,
    pub store: SharedStore,
    pub opener: &'a dyn Opener,
    pub notify: &'a Services<'a>,
    pub cwd: PathBuf,
    pub terminal: Option<&'a dyn Terminal>,
}

pub struct Streams<'a> {
    pub stdin: &'a mut dyn BufRead,
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
}

pub fn run<I, S>(arguments: I, context: &Context, streams: &mut Streams) -> u8
where
    I: IntoIterator<Item = S>,
    S: Into<std::ffi::OsString> + Clone,
{
    let cli = match Cli::try_parse_from(arguments) {
        Ok(cli) => cli,
        Err(error) => return usage(&error, streams),
    };
    if let Command::Hook { agent } = cli.command {
        commands::hook(agent, context, streams);
        return 0;
    }
    match commands::execute(cli.command, context, streams) {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(streams.stderr, "dedo: {error:#}");
            1
        }
    }
}

fn usage(error: &clap::Error, streams: &mut Streams) -> u8 {
    let text = error.render().to_string();
    let sink = if error.use_stderr() {
        &mut streams.stderr
    } else {
        &mut streams.stdout
    };
    let _ = write!(sink, "{text}");
    u8::try_from(error.exit_code()).unwrap_or(2)
}
