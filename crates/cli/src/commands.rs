mod due;
mod pull;
mod runbook;
mod sync;
mod test_import;

use crate::args::{AuthCommand, ClaudeCodeEvent, Command, HookAgent, TestCommand, TokenCommand};
use crate::client::{Client, Connection, endpoint};
use crate::config::Config;
use crate::hook::{Place, claude_code};
use crate::keyring::Token;
use crate::notify;
use crate::render::{self, Hit, Listing, TokenInfo};
use crate::sync::PullOptions;
use crate::{Context, Streams};
use anyhow::{Context as _, anyhow, bail};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::io::Write;
use std::time::Duration;
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};
use url::Url;

const TIMEOUT: Duration = Duration::from_secs(30);
const TREE_DEPTH: usize = 16;
const REPORT_DAYS: i64 = 7;

#[derive(Deserialize)]
struct Panelled {
    panel: String,
}

#[derive(Deserialize)]
struct Requested {
    summary: String,
    url: String,
}

pub fn hook(agent: HookAgent, context: &Context, streams: &mut Streams) {
    let HookAgent::ClaudeCode { event } = agent;
    let mut input = String::new();
    if let Err(error) = streams.stdin.read_to_string(&mut input) {
        eprintln!("dedo hook: cannot read the hook input: {error}");
        return;
    }
    let output = match event {
        ClaudeCodeEvent::PreToolUse => claude_code::pre_tool_use(&input, &context.dirs.home),
        ClaudeCodeEvent::PostToolUse => claude_code::post_tool_use(&input, context).map(|()| None),
        ClaudeCodeEvent::PostToolUseFailure => {
            claude_code::post_tool_use_failure(&input, context).map(|()| None)
        }
        ClaudeCodeEvent::SessionStart => Ok(claude_code::session_start(&input, context)),
        ClaudeCodeEvent::UserPromptSubmit => claude_code::user_prompt_submit(&input, context),
        ClaudeCodeEvent::Stop => claude_code::stop(&input, context, streams.stderr),
        ClaudeCodeEvent::SessionEnd => claude_code::session_end(&input, context).map(|()| None),
    };
    match output {
        Ok(Some(line)) => {
            let _ = writeln!(streams.stdout, "{line}");
        }
        Ok(None) => {}
        Err(error) => {
            let _ = writeln!(streams.stderr, "dedo hook: {error:#}");
        }
    }
}

pub fn execute(command: Command, context: &Context, streams: &mut Streams) -> anyhow::Result<()> {
    match command {
        Command::Login { server } => login(context, streams, server),
        Command::Logout => logout(context, streams),
        Command::Auth {
            command: AuthCommand::Header { json },
        } => auth_header(context, streams, json),
        Command::Status => status(context, streams),
        Command::Search {
            query,
            project,
            kind,
        } => search(context, streams, query, project, kind),
        Command::Ls { path } => ls(context, streams, path),
        Command::Tree => tree(context, streams),
        Command::Report { since, until } => report(context, streams, since, until),
        Command::Sync { path } => sync::run(context, streams, path),
        Command::Pull {
            path,
            force,
            obsolete,
        } => pull::run(context, streams, path, PullOptions { force, obsolete }),
        Command::Due { project } => due::run(context, streams, project),
        Command::Notify { command } => notify::run(context, streams, command),
        Command::Token {
            command: TokenCommand::List,
        } => token_list(context, streams),
        Command::Token {
            command: TokenCommand::Revoke { label },
        } => token_revoke(context, streams, &label),
        Command::Confirm { id } => confirm(context, streams, &id),
        Command::Runbook { id, step, list } => runbook::run(context, streams, &id, &step, list),
        Command::Test {
            command:
                TestCommand::Import {
                    report,
                    command,
                    environment,
                    executes,
                    project,
                    title,
                },
        } => test_import::run(
            context,
            streams,
            test_import::Import {
                report,
                command,
                environment,
                executes,
                project,
                title,
            },
        ),
        Command::Hook { .. } => unreachable!("hooks are run before commands"),
    }
}

fn connect(context: &Context) -> anyhow::Result<Connection> {
    Connection::open(context.dirs, &context.store, TIMEOUT)?.ok_or_else(not_logged_in)
}

fn not_logged_in() -> anyhow::Error {
    anyhow!("not logged in; run dedo login")
}

fn place(context: &Context) -> Place {
    Place::of(&context.cwd, &context.dirs.home)
}

fn normalize(server: &str) -> anyhow::Result<String> {
    let url = Url::parse(server).with_context(|| format!("{server} is not a URL"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        bail!("{server} is not an http or https URL");
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn read_token(context: &Context, streams: &mut Streams) -> anyhow::Result<Token> {
    let typed = if context.terminal.is_some() {
        rpassword::prompt_password("Token: ")
    } else {
        let mut line = String::new();
        streams.stdin.read_line(&mut line).map(|_| line)
    }
    .context("cannot read the token")?;
    let typed = typed.trim().to_owned();
    if typed.is_empty() {
        bail!("the token is empty");
    }
    Ok(Token::new(typed))
}

fn login(context: &Context, streams: &mut Streams, server: Option<String>) -> anyhow::Result<()> {
    let existing = Config::load(context.dirs)?;
    let server = match (server, &existing) {
        (Some(server), _) => normalize(&server)?,
        (None, Some(config)) => config.server.clone(),
        (None, None) => bail!("no server is configured; run dedo login --server <url>"),
    };
    let token = read_token(context, streams)?;
    Client::new(&server, token.clone(), TIMEOUT)?
        .get(&["api", "v1", "tokens"], &[])
        .context("the server did not accept the token")?;
    context.store.set(&server, &token)?;
    let mut config = existing.unwrap_or_else(|| Config::new(server.clone()));
    config.server = server.clone();
    config.save(context.dirs)?;
    writeln!(streams.stdout, "Logged in to {server}")?;
    Ok(())
}

fn logout(context: &Context, streams: &mut Streams) -> anyhow::Result<()> {
    let Some(config) = Config::load(context.dirs)? else {
        writeln!(streams.stdout, "Not logged in")?;
        return Ok(());
    };
    context.store.delete(&config.server)?;
    writeln!(streams.stdout, "Logged out of {}", config.server)?;
    Ok(())
}

fn auth_header(context: &Context, streams: &mut Streams, as_json: bool) -> anyhow::Result<()> {
    let config = Config::load(context.dirs)?.ok_or_else(not_logged_in)?;
    let token = context
        .store
        .get(&config.server)?
        .ok_or_else(not_logged_in)?;
    let value = format!("Bearer {}", token.expose());
    if as_json {
        writeln!(streams.stdout, "{}", json!({"Authorization": value}))?;
        return Ok(());
    }
    writeln!(streams.stdout, "Authorization: {value}")?;
    Ok(())
}

fn status(context: &Context, streams: &mut Streams) -> anyhow::Result<()> {
    let connection = connect(context)?;
    let place = place(context);
    let mut query = place.query();
    query.push(("level", "full"));
    let answer: Panelled = connection
        .client
        .get(&["api", "v1", "panel"], &query)?
        .json()?;
    if answer.panel.is_empty() {
        writeln!(streams.stdout, "No project matches this folder.")?;
        return Ok(());
    }
    writeln!(streams.stdout, "{}", answer.panel.trim_end())?;
    Ok(())
}

fn search(
    context: &Context,
    streams: &mut Streams,
    query: String,
    project: Option<String>,
    kind: Option<String>,
) -> anyhow::Result<()> {
    let connection = connect(context)?;
    let mut body = Map::new();
    body.insert("query".into(), Value::String(query));
    if let Some(project) = project {
        body.insert("project".into(), Value::String(project));
    }
    if let Some(kind) = kind {
        body.insert("kind".into(), Value::String(kind));
    }
    let hits: Vec<Hit> = connection
        .client
        .post(&["api", "v1", "search"], &Value::Object(body))?
        .json()?;
    write!(streams.stdout, "{}", render::hits(&hits))?;
    Ok(())
}

fn list(client: &Client, place: &Place, path: Option<&str>) -> anyhow::Result<Listing> {
    let mut body = Map::new();
    body.insert(
        "path".into(),
        Value::String(path.unwrap_or_default().to_owned()),
    );
    place.describe(&mut body);
    Ok(client
        .post(&["api", "v1", "list"], &Value::Object(body))?
        .json()?)
}

fn ls(context: &Context, streams: &mut Streams, path: Option<String>) -> anyhow::Result<()> {
    let connection = connect(context)?;
    let listing = list(&connection.client, &place(context), path.as_deref())?;
    write!(streams.stdout, "{}", render::listing(&listing, 0))?;
    Ok(())
}

fn tree(context: &Context, streams: &mut Streams) -> anyhow::Result<()> {
    let connection = connect(context)?;
    branch(
        &connection.client,
        &place(context),
        None,
        0,
        &mut *streams.stdout,
    )
}

fn branch(
    client: &Client,
    place: &Place,
    path: Option<&str>,
    depth: usize,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let listing = list(client, place, path)?;
    for folder in &listing.folders {
        write!(out, "{}", render::folder(folder, depth))?;
        if depth < TREE_DEPTH {
            branch(client, place, Some(&folder.path), depth + 1, out)?;
        }
    }
    for item in &listing.items {
        write!(out, "{}", render::item(item, depth))?;
    }
    Ok(())
}

fn parse_time(text: &str) -> anyhow::Result<OffsetDateTime> {
    if let Ok(moment) = OffsetDateTime::parse(text, &Rfc3339) {
        return Ok(moment);
    }
    let format = time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")?;
    let date = Date::parse(text, &format)
        .with_context(|| format!("{text} is neither a date (2026-12-01) nor an RFC 3339 time"))?;
    Ok(date.midnight().assume_utc())
}

fn report(
    context: &Context,
    streams: &mut Streams,
    since: Option<String>,
    until: Option<String>,
) -> anyhow::Result<()> {
    let connection = connect(context)?;
    let since = match since {
        Some(text) => parse_time(&text)?,
        None => OffsetDateTime::now_utc() - time::Duration::days(REPORT_DAYS),
    };
    let mut body = Map::new();
    body.insert("since".into(), Value::String(since.format(&Rfc3339)?));
    if let Some(until) = until {
        let until = parse_time(&until)?.format(&Rfc3339)?;
        body.insert("until".into(), Value::String(until));
    }
    place(context).describe(&mut body);
    let markdown = connection
        .client
        .post(&["api", "v1", "report"], &Value::Object(body))?
        .text();
    writeln!(streams.stdout, "{}", markdown.trim_end())?;
    Ok(())
}

fn token_list(context: &Context, streams: &mut Streams) -> anyhow::Result<()> {
    let connection = connect(context)?;
    let tokens: Vec<TokenInfo> = connection
        .client
        .get(&["api", "v1", "tokens"], &[])?
        .json()?;
    write!(streams.stdout, "{}", render::tokens(&tokens))?;
    Ok(())
}

fn token_revoke(context: &Context, streams: &mut Streams, label: &str) -> anyhow::Result<()> {
    let connection = connect(context)?;
    let requested: Requested = connection
        .client
        .post(&["api", "v1", "tokens", label, "revoke"], &json!({}))?
        .json()?;
    writeln!(streams.stdout, "{}", requested.summary)?;
    writeln!(streams.stdout, "Confirm it at {}", requested.url)?;
    Ok(())
}

fn confirm(context: &Context, streams: &mut Streams, id: &str) -> anyhow::Result<()> {
    let config = Config::load(context.dirs)?.ok_or_else(not_logged_in)?;
    let base = Url::parse(&config.server).context("the configured server is not a URL")?;
    let url = endpoint(&base, &["confirm", id], &[])?;
    context
        .opener
        .open(url.as_str())
        .with_context(|| format!("cannot open {url}"))?;
    writeln!(streams.stdout, "Opened {url}")?;
    Ok(())
}
