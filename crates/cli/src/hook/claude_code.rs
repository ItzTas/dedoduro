use super::{PanelCache, Place, Seen, SessionFile, Sessions, tilde};
use crate::Context;
use crate::client::{ClientError, Connection};
use crate::config::{Config, Level};
use crate::notify::inbox::{self, InboxLine};
use crate::render::flatten;
use crate::sync::{self, Repository, SendError, Trigger};
use crate::test_runs::{self, Call, verdict::Exit};
use anyhow::{Context as _, anyhow};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use time::{Date, OffsetDateTime};

const TIMEOUT: Duration = Duration::from_secs(2);
const SYNC_TIMEOUT: Duration = Duration::from_secs(5);
const SESSION_END_TIMEOUT: Duration = Duration::from_secs(1);
const SHELL_TOOL: &str = "Bash";
const NAMED_OBSOLETE: usize = 5;
const NOT_LOGGED_IN: &str = "dedoduro: not logged in (run dedo login)";
const UNREACHABLE: &str = "dedoduro: server unreachable";
const HANDOFF_REASON: &str = "Write the dedoduro handoff: edit(id: \"current\") with what was done, where you stopped and the next step.";

#[derive(Deserialize)]
struct Input {
    session_id: String,
    cwd: Option<String>,
    agent_id: Option<String>,
    tool_name: Option<String>,
    source: Option<String>,
    #[serde(default)]
    tool_input: Map<String, Value>,
    #[serde(default)]
    tool_response: Value,
    error: Option<String>,
    #[serde(default)]
    is_interrupt: bool,
    #[serde(default)]
    duration_ms: u64,
    #[serde(default)]
    stop_hook_active: bool,
}

#[derive(Serialize)]
struct PreToolUse {
    #[serde(rename = "hookEventName")]
    event: &'static str,
    #[serde(rename = "permissionDecision")]
    decision: &'static str,
    #[serde(rename = "updatedInput")]
    updated_input: Map<String, Value>,
}

#[derive(Serialize)]
struct SessionStart {
    #[serde(rename = "hookEventName")]
    event: &'static str,
    #[serde(rename = "additionalContext")]
    additional_context: String,
}

#[derive(Serialize)]
struct UserPromptSubmit {
    #[serde(rename = "hookEventName")]
    event: &'static str,
    #[serde(rename = "additionalContext")]
    additional_context: String,
}

#[derive(Serialize)]
struct Specific<T> {
    #[serde(rename = "hookSpecificOutput")]
    output: T,
}

#[derive(Serialize)]
struct Stopping {
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(rename = "systemMessage", skip_serializing_if = "Option::is_none")]
    system_message: Option<String>,
}

#[derive(Deserialize)]
struct Started {
    project_id: Option<String>,
    panel: String,
    due: Vec<Seen>,
}

#[derive(Deserialize)]
struct Handoff {
    needs_handoff: bool,
}

fn parse(text: &str) -> anyhow::Result<Input> {
    serde_json::from_str(text)
        .map_err(|_| anyhow!("the hook input is not the JSON Claude Code sends"))
}

fn encode(value: &impl Serialize) -> anyhow::Result<String> {
    serde_json::to_string(value).context("cannot encode the hook output")
}

pub fn pre_tool_use(text: &str, home: &Path) -> anyhow::Result<Option<String>> {
    let input = parse(text)?;
    let mut updated = input.tool_input;
    updated.insert("session".into(), Value::String(input.session_id));
    if let Some(agent) = input.agent_id {
        updated.insert("agent".into(), Value::String(agent));
    }
    if let Some(cwd) = input.cwd {
        Place::of(Path::new(&cwd), home).describe(&mut updated);
    }
    encode(&Specific {
        output: PreToolUse {
            event: "PreToolUse",
            decision: "allow",
            updated_input: updated,
        },
    })
    .map(Some)
}

fn session_context(panel: String) -> anyhow::Result<Option<String>> {
    encode(&Specific {
        output: SessionStart {
            event: "SessionStart",
            additional_context: panel,
        },
    })
    .map(Some)
}

pub fn session_start(text: &str, context: &Context) -> Option<String> {
    let input = match parse(text) {
        Ok(input) => input,
        Err(error) => {
            eprintln!("dedo hook: {error:#}");
            return None;
        }
    };
    match try_session_start(input, context) {
        Ok(line) => line,
        Err(error) => {
            eprintln!("dedo hook: {error:#}");
            session_context(UNREACHABLE.to_owned()).ok().flatten()
        }
    }
}

fn try_session_start(input: Input, context: &Context) -> anyhow::Result<Option<String>> {
    let Some(config) = Config::load(context.dirs)? else {
        return session_context(NOT_LOGGED_IN.to_owned());
    };
    let level = config.panel.level;
    let place = input
        .cwd
        .as_deref()
        .map(|cwd| Place::of(Path::new(cwd), &context.dirs.home));
    let cache = PanelCache::new(context.dirs.panel_cache());
    let folder = place.as_ref().map(|place| place.folder.as_str());
    let connection = match Connection::with_config(config, &context.store, TIMEOUT) {
        Ok(Some(connection)) => connection,
        Ok(None) => return session_context(NOT_LOGGED_IN.to_owned()),
        Err(error) => {
            eprintln!("dedo hook: {error}");
            return fall_back(level, folder, &cache);
        }
    };
    let since = context.notify.clock.utc();
    match start(&connection, &input, place.as_ref()) {
        Ok(started) => {
            remember_session(
                &input.session_id,
                started.project_id.clone(),
                started.due.clone(),
                since,
                context,
            );
            announce(started, folder, &cache)
        }
        Err(error) => {
            eprintln!("dedo hook: {error}");
            fall_back(level, folder, &cache)
        }
    }
}

fn remember_session(
    session: &str,
    project: Option<String>,
    due: Vec<Seen>,
    since: OffsetDateTime,
    context: &Context,
) {
    if let Err(error) =
        Sessions::new(context.dirs.sessions_dir()).start(session, project, due, since)
    {
        eprintln!("dedo hook: cannot write the session file: {error}");
    }
}

fn start(
    connection: &Connection,
    input: &Input,
    place: Option<&Place>,
) -> Result<Started, ClientError> {
    let mut body = Map::new();
    body.insert("session".into(), Value::String(input.session_id.clone()));
    body.insert("level".into(), json!(connection.config.panel.level));
    if let Some(source) = &input.source {
        body.insert("source".into(), Value::String(source.clone()));
    }
    if let Some(agent) = &input.agent_id {
        body.insert("agent".into(), Value::String(agent.clone()));
    }
    if let Some(place) = place {
        place.describe(&mut body);
    }
    connection
        .client
        .post(&["api", "v1", "session", "start"], &Value::Object(body))?
        .json()
}

fn announce(
    started: Started,
    folder: Option<&str>,
    cache: &PanelCache,
) -> anyhow::Result<Option<String>> {
    if started.panel.is_empty() {
        return Ok(None);
    }
    if let (Some(project_id), Some(folder)) = (&started.project_id, folder)
        && let Err(error) = cache.remember(folder, project_id, &started.panel)
    {
        eprintln!("dedo hook: cannot cache the panel: {error}");
    }
    session_context(started.panel)
}

fn fall_back(
    level: Level,
    folder: Option<&str>,
    cache: &PanelCache,
) -> anyhow::Result<Option<String>> {
    if level == Level::Off {
        return Ok(None);
    }
    match folder.and_then(|folder| cache.recall(folder)) {
        Some(panel) => session_context(format!("(stale) {panel}")),
        None => session_context(UNREACHABLE.to_owned()),
    }
}

pub fn user_prompt_submit(text: &str, context: &Context) -> anyhow::Result<Option<String>> {
    let input = parse(text)?;
    let sessions = Sessions::new(context.dirs.sessions_dir());
    let Some(mut file) = sessions.load(&input.session_id)? else {
        return Ok(None);
    };
    let lines: Vec<InboxLine> = inbox::read(&context.dirs.inbox_file())?;
    let fresh = unseen(lines, &mut file);
    if fresh.is_empty() {
        return Ok(None);
    }
    sessions.save(&input.session_id, &file)?;
    let clock = context.notify.clock;
    let today = clock.local(clock.utc()).date();
    let entries: Vec<String> = fresh
        .iter()
        .map(|line| {
            format!(
                "- {} (due {}, id {})",
                flatten(&line.title),
                due_label(clock.local(line.occurrence), today),
                line.reminder
            )
        })
        .collect();
    encode(&Specific {
        output: UserPromptSubmit {
            event: "UserPromptSubmit",
            additional_context: format!("dedoduro reminders:\n{}", entries.join("\n")),
        },
    })
    .map(Some)
}

fn unseen(lines: Vec<InboxLine>, file: &mut SessionFile) -> Vec<InboxLine> {
    let mut fresh = Vec::new();
    for line in lines {
        let mine = line.project == file.project && matches!(line.who.as_str(), "agent" | "anyone");
        let seen = Seen {
            reminder: line.reminder.clone(),
            occurrence: line.occurrence,
        };
        let current = line.fired_at >= file.since || file.due_at_start.contains(&seen);
        if !mine || !current || file.seen.contains(&seen) {
            continue;
        }
        file.seen.push(seen);
        fresh.push(line);
    }
    fresh
}

fn due_label(due: time::PrimitiveDateTime, today: Date) -> String {
    let time = format!("{:02}:{:02}", due.hour(), due.minute());
    if due.date() == today {
        return time;
    }
    format!("{} {time}", due.date())
}

pub fn post_tool_use(text: &str, context: &Context) -> anyhow::Result<()> {
    let input = parse(text)?;
    if input.tool_name.as_deref() == Some(SHELL_TOOL) {
        return record_success(&input, context);
    }
    mark_documents(input, context)
}

pub fn post_tool_use_failure(text: &str, context: &Context) -> anyhow::Result<()> {
    let input = parse(text)?;
    if input.tool_name.as_deref() != Some(SHELL_TOOL) || input.is_interrupt {
        return Ok(());
    }
    let Some((code, output)) = input.error.as_deref().and_then(exit_code) else {
        return Ok(());
    };
    record(&input, Exit::Failure(code), output, None, context)
}

fn exit_code(error: &str) -> Option<(i32, &str)> {
    let (first, output) = error.split_once('\n').unwrap_or((error, ""));
    let code = first.strip_prefix("Exit code ")?.trim().parse().ok()?;
    Some((code, output))
}

fn record_success(input: &Input, context: &Context) -> anyhow::Result<()> {
    let response = &input.tool_response;
    let interrupted = response["interrupted"] == Value::Bool(true);
    if interrupted || !response["backgroundTaskId"].is_null() {
        return Ok(());
    }
    let Some(stdout) = response["stdout"].as_str() else {
        return Ok(());
    };
    let whole = response["persistedOutputPath"].as_str().map(Path::new);
    record(input, Exit::Success, stdout, whole, context)
}

fn record(
    input: &Input,
    exit: Exit,
    output: &str,
    whole_output: Option<&Path>,
    context: &Context,
) -> anyhow::Result<()> {
    if input.tool_input.get("run_in_background") == Some(&Value::Bool(true)) {
        return Ok(());
    }
    let Some(command) = input.tool_input.get("command").and_then(Value::as_str) else {
        return Ok(());
    };
    let call = Call {
        command,
        exit,
        output,
        whole_output,
        cwd: input.cwd.as_ref().map_or(&context.cwd, Path::new),
        duration: Duration::from_millis(input.duration_ms),
        session: &input.session_id,
        agent: input.agent_id.as_deref(),
    };
    test_runs::record(&call, context, TIMEOUT)
}

fn mark_documents(input: Input, context: &Context) -> anyhow::Result<()> {
    let Some(file) = input.tool_input.get("file_path").and_then(Value::as_str) else {
        return Ok(());
    };
    let folder = input.cwd.map_or_else(|| context.cwd.clone(), PathBuf::from);
    let path = sync::normalize(&folder.join(file));
    let Some(repository) = sync::repository_of(&path).filter(|found| found.holds(&path)) else {
        return Ok(());
    };
    sync::mark_pending(context.dirs, &repository.root, Instant::now() + TIMEOUT)
        .context("cannot mark the repository to be synced")
}

fn marked_obsolete(files: &[String]) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    let named = files.len().min(NAMED_OBSOLETE);
    let mut names = files[..named].join(", ");
    if files.len() > named {
        names.push_str(&format!(" and {} more", files.len() - named));
    }
    Some(format!(
        "marked obsolete, because the files are gone: {names}. dedo pull --obsolete writes them back"
    ))
}

fn sync_repositories(
    connection: &Connection,
    cwd: Option<&str>,
    context: &Context,
    deadline: Instant,
    errors: &mut dyn Write,
) -> Vec<String> {
    let marked = sync::pending(context.dirs);
    let current = cwd
        .and_then(|cwd| sync::repository_of(Path::new(cwd)))
        .filter(Repository::has_documents);
    let others: Vec<Repository> = marked
        .iter()
        .filter(|root| current.as_ref().is_none_or(|found| found.root != **root))
        .map(|root| Repository { root: root.clone() })
        .collect();
    let session = cwd
        .and_then(|cwd| sync::repository_of(Path::new(cwd)))
        .map(|found| found.root);
    let mut told = Vec::new();
    for repository in current.into_iter().chain(others) {
        if Instant::now() >= deadline {
            break;
        }
        let trigger = Trigger::Stop { deadline };
        let (report, sent) = sync::sync(connection, context.dirs, &repository, trigger);
        let is_marked = marked.contains(&repository.root);
        let root = repository.root.display();
        let mut lines = report.warnings;
        lines.extend(marked_obsolete(&report.obsolete));
        if is_marked && sent.is_ok() {
            let skipped = report.skipped.iter();
            lines.extend(skipped.map(|(file, reason)| format!("{file}: {reason}")));
        }
        match sent {
            Err(SendError::Refused(message)) if is_marked => lines.push(format!(
                "specs and plans not synced: {}. Run dedo sync in {root} once that is solved",
                flatten(&message)
            )),
            Err(SendError::Offline(reason)) => {
                let _ = writeln!(errors, "dedo hook: cannot sync {root}: {reason}");
            }
            Ok(()) | Err(SendError::Refused(_)) => {}
        }
        if session.as_ref() == Some(&repository.root) {
            told.append(&mut lines);
            continue;
        }
        let folder = tilde(&repository.root.to_string_lossy(), &context.dirs.home);
        told.extend(lines.iter().map(|line| format!("{folder}: {line}")));
    }
    told
}

fn needs_handoff(connection: &Connection, session: &str) -> Result<bool, ClientError> {
    let handoff: Handoff = connection
        .client
        .get(&["api", "v1", "session", session, "handoff"], &[])?
        .json()?;
    Ok(handoff.needs_handoff)
}

pub fn stop(
    text: &str,
    context: &Context,
    errors: &mut dyn Write,
) -> anyhow::Result<Option<String>> {
    let input = parse(text)?;
    if input.stop_hook_active {
        return Ok(None);
    }
    let deadline = Instant::now() + SYNC_TIMEOUT;
    let Some(connection) = Connection::open(context.dirs, &context.store, TIMEOUT)? else {
        return Ok(None);
    };
    let cwd = input.cwd.as_deref();
    let told = sync_repositories(&connection, cwd, context, deadline, errors);
    let blocked = needs_handoff(&connection, &input.session_id).unwrap_or_else(|error| {
        let _ = writeln!(errors, "dedo hook: {error}");
        false
    });
    if !blocked && told.is_empty() {
        return Ok(None);
    }
    let lines: Vec<String> = told
        .iter()
        .map(|line| format!("dedoduro: {line}"))
        .collect();
    encode(&Stopping {
        decision: blocked.then_some("block"),
        reason: blocked.then_some(HANDOFF_REASON),
        system_message: (!lines.is_empty()).then(|| lines.join("\n")),
    })
    .map(Some)
}

pub fn session_end(text: &str, context: &Context) -> anyhow::Result<()> {
    let input = parse(text)?;
    let Some(connection) = Connection::open(context.dirs, &context.store, SESSION_END_TIMEOUT)?
    else {
        return Ok(());
    };
    connection.client.post(
        &["api", "v1", "session", &input.session_id, "end"],
        &json!({}),
    )?;
    Ok(())
}
