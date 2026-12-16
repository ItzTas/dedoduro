use clap::{Parser, Subcommand};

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
        #[arg(long)]
        label: Option<String>,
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
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    Confirm {
        id: String,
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
    SessionStart,
    Stop,
    SessionEnd,
}
