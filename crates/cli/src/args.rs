use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "dedo", version, about = "The dedoduro diary from the terminal")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    Login {
        #[arg(long)]
        server: Option<String>,
    },
    Logout,
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    Status,
    Search {
        query: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        kind: Option<String>,
    },
    Ls {
        path: Option<String>,
    },
    Tree,
    Report {
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
    },
    Sync {
        path: Option<PathBuf>,
    },
    Pull {
        path: Option<PathBuf>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        obsolete: bool,
    },
    Due {
        #[arg(long)]
        project: Option<String>,
    },
    Notify {
        #[command(subcommand)]
        command: Option<NotifyCommand>,
    },
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    Confirm {
        id: String,
    },
    Runbook {
        id: String,
        #[arg(long)]
        step: Vec<String>,
        #[arg(long)]
        list: bool,
    },
    Test {
        #[command(subcommand)]
        command: TestCommand,
    },
    Hook {
        #[command(subcommand)]
        agent: HookAgent,
    },
}

#[derive(Subcommand)]
pub enum AuthCommand {
    Header {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
pub enum TestCommand {
    Import {
        report: PathBuf,
        #[arg(long)]
        command: Option<String>,
        #[arg(long)]
        environment: Option<String>,
        #[arg(long)]
        executes: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        title: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum NotifyCommand {
    Fire { reminder: String, occurrence: i64 },
    Install,
    Uninstall,
}

#[derive(Subcommand)]
pub enum TokenCommand {
    List,
    Revoke { label: String },
}

#[derive(Subcommand)]
pub enum HookAgent {
    ClaudeCode {
        #[command(subcommand)]
        event: ClaudeCodeEvent,
    },
}

#[derive(Subcommand, Clone, Copy)]
pub enum ClaudeCodeEvent {
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    SessionStart,
    UserPromptSubmit,
    Stop,
    SessionEnd,
}
