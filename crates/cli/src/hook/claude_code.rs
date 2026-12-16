use super::{PanelCache, Place};
use crate::Context;
use crate::client::{ClientError, Connection};
use crate::config::{Config, Level};
use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(2);
const SESSION_END_TIMEOUT: Duration = Duration::from_secs(1);
const NOT_LOGGED_IN: &str = "dedoduro: not logged in (run dedo login)";
const UNREACHABLE: &str = "dedoduro: server unreachable";
const HANDOFF_REASON: &str = "Write the dedoduro handoff: edit(id: \"current\") with what was done, where you stopped and the next step.";

#[derive(Deserialize)]
struct Input {
    session_id: String,
    cwd: Option<String>,
    agent_id: Option<String>,
    source: Option<String>,
    #[serde(default)]
    tool_input: Map<String, Value>,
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
struct Specific<T> {
    #[serde(rename = "hookSpecificOutput")]
    output: T,
}

#[derive(Serialize)]
struct Block {
    decision: &'static str,
    reason: &'static str,
}

#[derive(Deserialize)]
struct Started {
    project_id: Option<String>,
    panel: String,
}

#[derive(Deserialize)]
struct Handoff {
    needs_handoff: bool,
}

fn parse(text: &str) -> anyhow::Result<Input> {
    serde_json::from_str(text).context("the hook input is not the JSON Claude Code sends")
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
    match start(&connection, &input, place.as_ref()) {
        Ok(started) => announce(started, folder, &cache),
        Err(error) => {
            eprintln!("dedo hook: {error}");
            fall_back(level, folder, &cache)
        }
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

pub fn stop(text: &str, context: &Context) -> anyhow::Result<Option<String>> {
    let input = parse(text)?;
    if input.stop_hook_active {
        return Ok(None);
    }
    let Some(connection) = Connection::open(context.dirs, &context.store, TIMEOUT)? else {
        return Ok(None);
    };
    let handoff: Handoff = connection
        .client
        .get(&["api", "v1", "session", &input.session_id, "handoff"], &[])?
        .json()?;
    if !handoff.needs_handoff {
        return Ok(None);
    }
    encode(&Block {
        decision: "block",
        reason: HANDOFF_REASON,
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
