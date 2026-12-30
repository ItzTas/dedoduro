mod command;
mod report;
pub mod verdict;

use crate::Context;
use crate::client::{ClientError, Connection};
use crate::config::Config;
use crate::hook::Place;
use crate::render::flatten;
use crate::sync;
use anyhow::{anyhow, bail};
use command::{Folder, Found, Output};
use serde_json::{Map, Value, json};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use verdict::{Exit, Verdict};

const WHOLE_OUTPUT_LIMIT: u64 = 16 * 1024 * 1024;

pub struct Call<'a> {
    pub command: &'a str,
    pub exit: Exit,
    pub output: &'a str,
    pub whole_output: Option<&'a Path>,
    pub cwd: &'a Path,
    pub duration: Duration,
    pub session: &'a str,
    pub agent: Option<&'a str>,
}

struct Run {
    found: Found,
    folder: PathBuf,
    started: OffsetDateTime,
    finished: OffsetDateTime,
}

pub fn record(call: &Call, context: &Context, timeout: Duration) -> anyhow::Result<()> {
    let config =
        Config::load(context.dirs).map_err(|error| anyhow!(flatten(&error.to_string())))?;
    let Some(config) = config.filter(|config| config.test_runs.record) else {
        return Ok(());
    };
    let Some(mut found) = command::find(call.command, &config.test_runs.commands) else {
        return Ok(());
    };
    if verdict::says_nothing(&found, call.exit) {
        return Ok(());
    }
    let Some(folder) = folder_of(&found.folder, call.cwd, &context.dirs.home) else {
        return Ok(());
    };
    let finished = context.notify.clock.utc();
    let started = finished - call.duration;
    let report = folder
        .canonicalize()
        .ok()
        .and_then(|real| {
            let extra = &config.test_runs.reports;
            report::fresh(&found, &real, extra, started.into(), finished.into())
        })
        .and_then(|path| fs::read_to_string(path).ok());
    let whole = call.whole_output.and_then(whole_output);
    if call.whole_output.is_some() && whole.is_none() {
        found.output = Output::Filtered;
    }
    let verdict = verdict::judge(&found, call.exit, whole.as_deref().unwrap_or(call.output));
    let report = report.filter(|xml| proves_a_result(xml, call.exit, found.tests));
    if report.is_none() && verdict.is_none() {
        return Ok(());
    }
    let run = Run {
        found,
        folder,
        started,
        finished,
    };
    let body = request(call, &run, &context.dirs.home)?;
    let Some(connection) = Connection::with_config(config, &context.store, timeout)? else {
        return Ok(());
    };
    send(&connection, &body, report, verdict.as_ref())
}

fn folder_of(folder: &Folder, cwd: &Path, home: &Path) -> Option<PathBuf> {
    let path = match folder {
        Folder::Unchanged => return Some(cwd.to_path_buf()),
        Folder::Unknown => return None,
        Folder::Literal(path) => path,
    };
    if path == "~" {
        return existing(home.to_path_buf());
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return existing(home.join(rest));
    }
    if path.starts_with('/') {
        return existing(PathBuf::from(path));
    }
    relative(Path::new(path), cwd)
}

fn existing(folder: PathBuf) -> Option<PathBuf> {
    let folder = sync::normalize(&folder);
    folder.is_dir().then_some(folder)
}

fn relative(path: &Path, cwd: &Path) -> Option<PathBuf> {
    let mut names: Vec<_> = path
        .components()
        .rev()
        .take_while(|part| !matches!(part, Component::ParentDir))
        .filter(|part| matches!(part, Component::Normal(_)))
        .collect();
    names.reverse();
    let entered = existing(cwd.join(path));
    let kept = cwd
        .ends_with(names.iter().collect::<PathBuf>())
        .then(|| cwd.to_path_buf());
    match (entered, kept) {
        (Some(entered), Some(kept)) => {
            let same = entered.canonicalize().ok()? == kept.canonicalize().ok()?;
            same.then_some(kept)
        }
        (entered, kept) => entered.or(kept),
    }
}

fn whole_output(path: &Path) -> Option<String> {
    if !fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    let file = fs::File::open(path).ok()?;
    file.take(WHOLE_OUTPUT_LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= WHOLE_OUTPUT_LIMIT).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

fn proves_a_result(report: &str, exit: Exit, tests: usize) -> bool {
    let shows_a_failure = report.contains("<failure") || report.contains("<error");
    shows_a_failure || exit == Exit::Success && tests == 1
}

fn request(call: &Call, run: &Run, home: &Path) -> anyhow::Result<Value> {
    let command = &run.found.command;
    let mut body = Map::new();
    body.insert("kind".into(), json!("test_run"));
    body.insert("title".into(), json!(format!("{command} on local")));
    body.insert("status".into(), json!("finished"));
    body.insert("session".into(), json!(call.session));
    if let Some(agent) = call.agent {
        body.insert("agent".into(), json!(agent));
    }
    Place::of(&run.folder, home).describe(&mut body);
    body.insert(
        "data".into(),
        json!({
            "mode": "automated",
            "recorded_by": "hook",
            "command": command,
            "environment": "local",
            "started_at": run.started.format(&Rfc3339)?,
            "finished_at": run.finished.format(&Rfc3339)?,
        }),
    );
    Ok(Value::Object(body))
}

fn with_report(body: &Value, xml: String, verdict: Option<&Verdict>) -> Value {
    let mut body = body.clone();
    body["junit_xml"] = Value::String(xml);
    if verdict.is_some_and(|verdict| verdict.failed) {
        body["data"]["result"] = json!("failed");
    }
    body
}

fn with_verdict(body: &Value, verdict: &Verdict) -> Value {
    let mut body = body.clone();
    body["data"]["result"] = json!(if verdict.failed { "failed" } else { "passed" });
    if let Some(counts) = verdict.counts {
        body["data"]["counts"] = json!(counts);
    }
    body
}

fn send(
    connection: &Connection,
    body: &Value,
    report: Option<String>,
    verdict: Option<&Verdict>,
) -> anyhow::Result<()> {
    let add = |body: &Value| connection.client.post(&["api", "v1", "add"], body);
    let reported = report.map(|xml| add(&with_report(body, xml, verdict)));
    let plain = verdict.map(|verdict| with_verdict(body, verdict));
    let sent = match (reported, plain) {
        (
            None
            | Some(Err(ClientError::Refused {
                status: 400 | 413, ..
            })),
            Some(plain),
        ) => add(&plain),
        (Some(sent), _) => sent,
        (None, None) => return Ok(()),
    };
    match sent {
        Ok(_) => Ok(()),
        Err(ClientError::Refused { code, .. })
            if matches!(code.as_str(), "no_project" | "ambiguous_project") =>
        {
            Ok(())
        }
        Err(ClientError::Refused { status, .. }) => {
            bail!("the server refused the test run (status {status})")
        }
        Err(error) => Err(error.into()),
    }
}
