use super::{connect, place};
use crate::{Context, Streams};
use anyhow::Context as _;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use time::OffsetDateTime;

const STAMP: &str = "[year][month][day]T[hour][minute][second]Z";

pub struct Import {
    pub report: PathBuf,
    pub command: Option<String>,
    pub environment: Option<String>,
    pub executes: Option<String>,
    pub project: Option<String>,
    pub title: Option<String>,
}

#[derive(Deserialize)]
struct Offer {
    upload: String,
    url: String,
}

#[derive(Deserialize)]
struct Written {
    id: String,
}

#[derive(Deserialize)]
struct Run {
    version: Version,
}

#[derive(Deserialize)]
struct Version {
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    result: Option<String>,
    #[serde(default)]
    counts: Counts,
}

#[derive(Default, Deserialize)]
struct Counts {
    passed: u32,
    failed: u32,
    skipped: u32,
}

fn stem(report: &std::path::Path) -> String {
    report
        .file_stem()
        .map_or_else(|| "report".to_owned(), |stem| stem.to_string_lossy().into())
}

fn title_of(import: &Import, stem: &str) -> String {
    if let Some(title) = &import.title {
        return title.clone();
    }
    let what = import.command.as_deref().unwrap_or(stem);
    let environment = import.environment.as_deref().unwrap_or("local");
    format!("{what} on {environment}")
}

fn summary(id: &str, data: &Data) -> String {
    let result = data.result.as_deref().unwrap_or("recorded");
    let parts: Vec<String> = [
        (data.counts.failed, "failed"),
        (data.counts.passed, "passed"),
        (data.counts.skipped, "skipped"),
    ]
    .into_iter()
    .filter(|(number, _)| *number > 0)
    .map(|(number, label)| format!("{number} {label}"))
    .collect();
    if parts.is_empty() {
        return format!("test run {id}: {result}");
    }
    format!("test run {id}: {result} ({})", parts.join(", "))
}

pub fn run(context: &Context, streams: &mut Streams, import: Import) -> anyhow::Result<()> {
    let path = context.cwd.join(&import.report);
    let bytes = std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
    let connection = connect(context)?;
    let place = place(context);
    let stem = stem(&import.report);
    let stamp =
        OffsetDateTime::now_utc().format(&time::format_description::parse_borrowed::<2>(STAMP)?)?;

    let mut request = Map::new();
    request.insert("path".into(), json!("test-runs/"));
    request.insert("name".into(), json!(format!("{stem}-{stamp}.xml")));
    request.insert("mime".into(), json!("application/xml"));
    if let Some(project) = &import.project {
        request.insert("project".into(), json!(project));
    }
    place.describe(&mut request);
    let offer: Offer = connection
        .client
        .post(&["api", "v1", "request_upload"], &Value::Object(request))?
        .json()?;
    connection
        .client
        .put_to(&offer.url, bytes)
        .context("cannot upload the report")?;

    let mut data = Map::new();
    if let Some(command) = &import.command {
        data.insert("command".into(), json!(command));
    }
    if let Some(environment) = &import.environment {
        data.insert("environment".into(), json!(environment));
    }
    let mut add = Map::new();
    add.insert("kind".into(), json!("test_run"));
    add.insert("title".into(), json!(title_of(&import, &stem)));
    add.insert("junit".into(), json!(offer.upload));
    add.insert("data".into(), Value::Object(data));
    if let Some(project) = &import.project {
        add.insert("project".into(), json!(project));
    }
    if let Some(procedure) = &import.executes {
        add.insert(
            "links".into(),
            json!([{"kind": "executes", "to": procedure}]),
        );
    }
    place.describe(&mut add);
    let written: Written = connection
        .client
        .post(&["api", "v1", "add"], &Value::Object(add))?
        .json()?;
    let run: Run = connection
        .client
        .post(&["api", "v1", "get"], &json!({"id": written.id}))?
        .json()?;
    writeln!(
        streams.stdout,
        "{}",
        summary(&written.id, &run.version.data)
    )?;
    Ok(())
}
