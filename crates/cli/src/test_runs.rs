mod command;
mod report;
pub mod verdict;

use crate::Context;
use crate::client::{ClientError, Connection};
use crate::config::Config;
use crate::hook::Place;
use crate::render::flatten;
use crate::sync;
use anyhow::{Context as _, anyhow, bail};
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
    let Some(reading) = folder_of(&found.folder, call.cwd, &context.dirs.home) else {
        return Ok(());
    };
    if reading.never_entered(call) {
        return Ok(());
    }
    let folder = reading.folder;
    let finished = context.notify.clock.utc();
    let started = time::Duration::try_from(call.duration)
        .ok()
        .and_then(|duration| finished.checked_sub(duration))
        .context("the duration of the command is out of range")?;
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
    let run = Run {
        found,
        folder,
        started,
        finished,
    };
    let body = request(call, &run, &context.dirs.home)?;
    let reported = report.and_then(|xml| with_report(&body, xml, verdict.as_ref()));
    let plain = verdict.map(|verdict| with_verdict(&body, &verdict));
    let (first, fallback) = match (reported, plain) {
        (Some(reported), plain) => (reported, plain),
        (None, Some(plain)) => (plain, None),
        (None, None) => return Ok(()),
    };
    let Some(connection) = Connection::with_config(config, &context.store, timeout)? else {
        return Ok(());
    };
    send(&connection, &first, fallback)
}

struct Reading {
    folder: PathBuf,
    already_there: bool,
}

impl Reading {
    fn entered(folder: PathBuf) -> Self {
        Self {
            folder,
            already_there: false,
        }
    }

    fn never_entered(&self, call: &Call) -> bool {
        self.already_there
            && matches!(call.exit, Exit::Failure(_))
            && call.output.lines().any(|line| line.contains("cd:"))
    }
}

fn folder_of(folder: &Folder, cwd: &Path, home: &Path) -> Option<Reading> {
    let path = match folder {
        Folder::Unchanged => return Some(Reading::entered(cwd.to_path_buf())),
        Folder::Unknown => return None,
        Folder::Literal(path) => path,
    };
    if path == "~" {
        return existing(home.to_path_buf()).map(Reading::entered);
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return existing(home.join(rest)).map(Reading::entered);
    }
    if path.starts_with('/') {
        return existing(PathBuf::from(path)).map(Reading::entered);
    }
    relative(Path::new(path), cwd)
}

fn existing(folder: PathBuf) -> Option<PathBuf> {
    let folder = sync::normalize(&folder);
    folder.is_dir().then_some(folder)
}

fn relative(path: &Path, cwd: &Path) -> Option<Reading> {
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
            same.then(|| Reading::entered(kept))
        }
        (None, Some(kept)) => Some(Reading {
            folder: kept,
            already_there: true,
        }),
        (entered, None) => entered.map(Reading::entered),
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

#[derive(Debug, PartialEq, Eq)]
enum Part {
    LeftOut,
    Sent,
    SentAsFailed,
}

fn part_of(report: &str, verdict: Option<&Verdict>) -> Part {
    let passed = verdict.is_some_and(|verdict| !verdict.failed);
    if shows_a_failure(report) {
        return if passed {
            Part::LeftOut
        } else {
            Part::SentAsFailed
        };
    }
    if passed && verdict.is_some_and(|verdict| verdict.counts.is_none()) {
        return Part::Sent;
    }
    Part::LeftOut
}

fn shows_a_failure(report: &str) -> bool {
    let hidden = [("<![CDATA[", "]]>"), ("<!--", "-->")];
    let mut rest = report;
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        if let Some((open, close)) = hidden.iter().find(|(open, _)| rest.starts_with(open)) {
            let Some(end) = rest[open.len()..].find(close) else {
                return false;
            };
            rest = &rest[open.len() + end + close.len()..];
            continue;
        }
        rest = &rest[1..];
        if ["failure", "error"].iter().any(|name| names(rest, name)) {
            return true;
        }
    }
    false
}

fn names(tag: &str, name: &str) -> bool {
    tag.strip_prefix(name).is_some_and(|rest| {
        !rest.starts_with(|next: char| next.is_alphanumeric() || "-_.:".contains(next))
    })
}

fn request(call: &Call, run: &Run, home: &Path) -> anyhow::Result<Value> {
    let command = flatten(&run.found.command);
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

fn with_report(body: &Value, xml: String, verdict: Option<&Verdict>) -> Option<Value> {
    let part = part_of(&xml, verdict);
    if part == Part::LeftOut {
        return None;
    }
    let mut body = body.clone();
    if part == Part::SentAsFailed {
        body["data"]["result"] = json!("failed");
    }
    body["junit_xml"] = Value::String(xml);
    Some(body)
}

fn with_verdict(body: &Value, verdict: &Verdict) -> Value {
    let mut body = body.clone();
    body["data"]["result"] = json!(if verdict.failed { "failed" } else { "passed" });
    if let Some(counts) = verdict.counts {
        body["data"]["counts"] = json!(counts);
    }
    body
}

fn send(connection: &Connection, first: &Value, fallback: Option<Value>) -> anyhow::Result<()> {
    let add = |body: &Value| connection.client.post(&["api", "v1", "add"], body);
    let sent = match (add(first), fallback) {
        (
            Err(ClientError::Refused {
                status: 400 | 413, ..
            }),
            Some(fallback),
        ) => add(&fallback),
        (sent, _) => sent,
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

#[cfg(test)]
mod tests {
    use super::*;
    use verdict::Counts;

    const FAILING: &str = "<testsuite><testcase><failure/></testcase></testsuite>";
    const CLEAN: &str = "<testsuite><testcase/></testsuite>";

    fn verdict(failed: bool) -> Verdict {
        Verdict {
            failed,
            counts: None,
        }
    }

    #[test]
    fn failure_in_the_report_of_a_failed_run_is_sent_as_failed() {
        assert_eq!(part_of(FAILING, Some(&verdict(true))), Part::SentAsFailed);
    }

    #[test]
    fn clean_report_of_a_failed_run_is_left_out() {
        assert_eq!(part_of(CLEAN, Some(&verdict(true))), Part::LeftOut);
    }

    #[test]
    fn failure_in_the_report_of_a_passed_run_is_left_out() {
        assert_eq!(part_of(FAILING, Some(&verdict(false))), Part::LeftOut);
    }

    #[test]
    fn clean_report_gives_a_passed_run_its_missing_counts() {
        assert_eq!(part_of(CLEAN, Some(&verdict(false))), Part::Sent);
    }

    #[test]
    fn clean_report_does_not_replace_the_counts_of_the_output() {
        let counted = Verdict {
            failed: false,
            counts: Some(Counts::default()),
        };
        assert_eq!(part_of(CLEAN, Some(&counted)), Part::LeftOut);
    }

    #[test]
    fn failure_in_the_report_alone_makes_a_failed_run() {
        assert_eq!(part_of(FAILING, None), Part::SentAsFailed);
    }

    #[test]
    fn clean_report_alone_is_left_out() {
        assert_eq!(part_of(CLEAN, None), Part::LeftOut);
    }

    #[test]
    fn failure_is_an_element_outside_cdata_and_comments() {
        for report in [
            "<failure>",
            "<failure message=\"x\">",
            "<error/>",
            "<a><![CDATA[x]]></a><error\n>",
            "<testsuites><failure",
        ] {
            assert!(shows_a_failure(report), "{report}");
        }
        for report in [
            "<a><![CDATA[<failure/>]]></a>",
            "<![CDATA[<error/>",
            "<!-- <failure/> -->",
            "<failures/><errorCount/><error-log/>",
            "&lt;failure>",
        ] {
            assert!(!shows_a_failure(report), "{report}");
        }
    }
}
