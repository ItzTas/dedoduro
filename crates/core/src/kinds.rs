use crate::error::CoreError;
use crate::model::Reference;
use crate::redact::Redactor;
use crate::schedule::Anchor;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::macros::datetime;
use time::{OffsetDateTime, UtcOffset};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KindDef {
    pub name: String,
    pub builtin: bool,
    pub summary: String,
    pub schema: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid data for kind {kind}: {}. Fields: {fields}", .errors.join("; "))]
pub struct InvalidData {
    pub kind: String,
    pub errors: Vec<String>,
    pub fields: String,
}

impl InvalidData {
    pub fn redacted(self) -> Self {
        let redactor = Redactor::new(Vec::new());
        Self {
            errors: self
                .errors
                .iter()
                .map(|text| redactor.redact(text).text)
                .collect(),
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogData {
    pub level: LogLevel,
    #[serde(with = "time::serde::rfc3339")]
    pub occurred_at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorData {
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    #[serde(default)]
    pub distinct: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    Low,
    Normal,
    High,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Who {
    Owner,
    Agent,
    Anyone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskData {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub due_at: Option<OffsetDateTime>,
    pub priority: Priority,
    pub who: Who,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub ended_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_line: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileData {
    pub key: String,
    pub mime: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Automated,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunResult {
    Passed,
    Failed,
    Partial,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaseResult {
    Passed,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Counts {
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub name: String,
    pub result: CaseResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<Reference>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Recorder {
    Hook,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestRunData {
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_by: Option<Recorder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<RunResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub finished_at: Option<OffsetDateTime>,
    #[serde(default)]
    pub counts: Counts,
    #[serde(default)]
    pub cases: Vec<Case>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Repeat {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReminderData {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<Repeat>,
    pub who: Who,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<Anchor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyData {}

pub type SolutionData = EmptyData;
pub type DocumentData = EmptyData;

fn typed<T: DeserializeOwned + Serialize>(data: &Value) -> Result<Value, String> {
    value(parsed::<T>(data)?)
}

fn builtin_fields(name: &str) -> Option<&'static str> {
    const NONE: &str = "none: this kind takes no data fields, send an empty object";
    let fields = std::collections::HashMap::from([
        (
            "log",
            "level (debug, info, warn or error; default info), occurred_at (RFC 3339 time; default now)",
        ),
        (
            "error",
            "message (required: the error text as it appeared), cause (optional text), distinct (true to record an error close to an existing one; default false)",
        ),
        (
            "task",
            "due_at (optional RFC 3339 time), priority (low, normal or high; default normal), who (owner, agent or anyone; default anyone)",
        ),
        (
            "session",
            "cwd (optional folder), started_at (RFC 3339 time; required), ended_at (optional RFC 3339 time)",
        ),
        (
            "project",
            "status_line (optional free sentence about the project's state)",
        ),
        (
            "file",
            "key (storage key), mime (media type), size (bytes), sha256 (lowercase hex of the stored bytes); all set by an upload, never by a caller",
        ),
        (
            "test_run",
            "mode (automated or manual; required), result (passed, failed or partial; set when the run finishes), command, environment, started_at (RFC 3339 time; default now), finished_at (RFC 3339 time; set when the run finishes), counts ({passed, failed, skipped}; computed from cases when omitted), cases (list of {name, result: passed, failed or skipped, message, refs}; an automated run keeps only its failed cases), recorded_by (hook; set by the plugin, never by an agent)",
        ),
        (
            "reminder",
            "at (RFC 3339 time; required; kept to whole seconds), repeat (daily, weekly, monthly or yearly; optional), who (owner, agent or anyone; default owner); anchor is set by the server (edit may send back the stored one). Snoozing keeps the schedule; to change when a repeating reminder recurs, drop it and add a new one",
        ),
        ("solution", NONE),
        ("document", NONE),
        ("note", NONE),
        ("comment", NONE),
        ("folder", NONE),
    ]);
    fields.get(name).copied()
}

fn schema_fields(kind: &KindDef) -> String {
    let Some(schema) = &kind.schema else {
        return "any object".to_string();
    };
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().cloned().collect::<Vec<_>>().join(", "));
    match properties {
        Some(names) => format!("{names}; schema: {schema}"),
        None => format!("schema: {schema}"),
    }
}

pub fn fields(kind: &KindDef) -> String {
    if kind.builtin
        && let Some(fields) = builtin_fields(&kind.name)
    {
        return fields.to_string();
    }
    schema_fields(kind)
}

fn invalid(kind: &KindDef, errors: Vec<String>) -> InvalidData {
    InvalidData {
        kind: kind.name.clone(),
        errors,
        fields: fields(kind),
    }
}

fn with_log_defaults(data: &mut Value, now: OffsetDateTime) -> Result<(), String> {
    let stamp = now
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|error| error.to_string())?;
    let Some(object) = data.as_object_mut() else {
        return Ok(());
    };
    object
        .entry("level")
        .or_insert_with(|| Value::String("info".to_string()));
    object.entry("occurred_at").or_insert(Value::String(stamp));
    Ok(())
}

fn with_run_defaults(data: &mut Value, now: OffsetDateTime) -> Result<(), String> {
    let stamp = now
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|error| error.to_string())?;
    let Some(object) = data.as_object_mut() else {
        return Ok(());
    };
    object.entry("started_at").or_insert(Value::String(stamp));
    Ok(())
}

fn with_defaults(name: &str, data: &mut Value, now: OffsetDateTime) -> Result<(), String> {
    if name == "task" {
        let Some(object) = data.as_object_mut() else {
            return Ok(());
        };
        object
            .entry("priority")
            .or_insert_with(|| Value::String("normal".to_string()));
        object
            .entry("who")
            .or_insert_with(|| Value::String("anyone".to_string()));
        return Ok(());
    }
    if name == "reminder" {
        let Some(object) = data.as_object_mut() else {
            return Ok(());
        };
        object
            .entry("who")
            .or_insert_with(|| Value::String("owner".to_string()));
        return Ok(());
    }
    if name == "log" {
        return with_log_defaults(data, now);
    }
    if name == "test_run" {
        return with_run_defaults(data, now);
    }
    Ok(())
}

fn storable(field: &str, at: OffsetDateTime) -> Result<OffsetDateTime, String> {
    const EARLIEST: OffsetDateTime = datetime!(0001-01-01 00:00 UTC);
    const LATEST: OffsetDateTime = datetime!(9999-12-30 00:00 UTC);
    at.checked_to_offset(UtcOffset::UTC)
        .filter(|utc| (EARLIEST..=LATEST).contains(utc))
        .ok_or_else(|| {
            format!(
                "{field} is out of range: use a time from 0001-01-01T00:00:00Z to 9999-12-30T00:00:00Z"
            )
        })
}

fn parsed<T: DeserializeOwned>(data: &Value) -> Result<T, String> {
    serde_json::from_value(data.clone()).map_err(|error| error.to_string())
}

fn value<T: Serialize>(typed: T) -> Result<Value, String> {
    serde_json::to_value(typed).map_err(|error| error.to_string())
}

fn typed_reminder(data: &Value) -> Result<Value, String> {
    let mut reminder: ReminderData = parsed(data)?;
    let whole = reminder
        .at
        .replace_nanosecond(0)
        .map_err(|error| error.to_string())?;
    reminder.at = storable("at", whole)?;
    value(reminder)
}

fn typed_test_run(data: &Value) -> Result<Value, String> {
    let mut run: TestRunData = parsed(data)?;
    run.started_at = storable("started_at", run.started_at)?;
    run.finished_at = run
        .finished_at
        .map(|finished| storable("finished_at", finished))
        .transpose()?;
    value(run)
}

fn typed_log(data: &Value) -> Result<Value, String> {
    let mut log: LogData = parsed(data)?;
    log.occurred_at = storable("occurred_at", log.occurred_at)?;
    value(log)
}

fn validate_builtin(name: &str, data: &Value) -> Result<Value, String> {
    match name {
        "reminder" => typed_reminder(data),
        "log" => typed_log(data),
        "error" => typed::<ErrorData>(data),
        "task" => typed::<TaskData>(data),
        "session" => typed::<SessionData>(data),
        "project" => typed::<ProjectData>(data),
        "file" => typed::<FileData>(data),
        "test_run" => typed_test_run(data),
        _ => typed::<EmptyData>(data),
    }
}

fn validate_schema(kind: &KindDef, schema: &Value, data: &Value) -> Result<Value, InvalidData> {
    let validator = jsonschema::validator_for(schema)
        .map_err(|error| invalid(kind, vec![format!("the kind's schema is invalid: {error}")]))?;
    let errors: Vec<String> = validator
        .iter_errors(data)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect();
    if errors.is_empty() {
        return Ok(data.clone());
    }
    Err(invalid(kind, errors))
}

pub fn validate(kind: &KindDef, data: &Value, now: OffsetDateTime) -> Result<Value, InvalidData> {
    let mut data = if data.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        data.clone()
    };
    if !kind.builtin {
        return match &kind.schema {
            Some(schema) => validate_schema(kind, schema, &data),
            None => Ok(data),
        };
    }
    with_defaults(&kind.name, &mut data, now).map_err(|error| invalid(kind, vec![error]))?;
    validate_builtin(&kind.name, &data).map_err(|error| invalid(kind, vec![error]))
}

pub fn check(kind: &KindDef, data: &Value, now: OffsetDateTime) -> Result<Value, CoreError> {
    Ok(validate(kind, data, now)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: OffsetDateTime = datetime!(2026-12-15 10:00 UTC);

    fn builtin(name: &str) -> KindDef {
        KindDef {
            name: name.to_string(),
            builtin: true,
            summary: String::new(),
            schema: None,
        }
    }

    #[test]
    fn log_defaults_level_and_occurred_at() {
        let data = validate(&builtin("log"), &json!({}), NOW).unwrap();

        assert_eq!(
            data,
            json!({"level": "info", "occurred_at": "2026-12-15T10:00:00Z"})
        );
    }

    #[test]
    fn error_requires_message() {
        let rejected = validate(&builtin("error"), &json!({"cause": "x"}), NOW).unwrap_err();

        assert_eq!(rejected.kind, "error");
        assert!(rejected.errors[0].contains("message"));
        let accepted = validate(&builtin("error"), &json!({"message": "boom"}), NOW).unwrap();
        assert_eq!(accepted, json!({"message": "boom", "distinct": false}));
    }

    #[test]
    fn unknown_field_lists_kind_fields() {
        let rejected =
            validate(&builtin("error"), &json!({"message": "m", "oops": 1}), NOW).unwrap_err();

        assert!(rejected.errors[0].contains("oops"));
        assert!(rejected.fields.contains("message"));
        assert!(rejected.fields.contains("cause"));
    }

    #[test]
    fn task_priority_rejects_urgent() {
        let rejected = validate(&builtin("task"), &json!({"priority": "urgent"}), NOW).unwrap_err();
        let accepted = validate(&builtin("task"), &json!({"priority": "high"}), NOW).unwrap();

        assert!(rejected.errors[0].contains("urgent"));
        assert_eq!(accepted, json!({"priority": "high", "who": "anyone"}));
    }

    #[test]
    fn custom_kind_validates_against_schema() {
        let kind = KindDef {
            name: "decision".to_string(),
            builtin: false,
            summary: "a decision".to_string(),
            schema: Some(json!({
                "type": "object",
                "required": ["choice"],
                "properties": {"choice": {"type": "string"}},
                "additionalProperties": false
            })),
        };

        let accepted = validate(&kind, &json!({"choice": "rust"}), NOW).unwrap();
        let rejected = validate(&kind, &json!({"choice": 3}), NOW).unwrap_err();

        assert_eq!(accepted, json!({"choice": "rust"}));
        assert_eq!(rejected.kind, "decision");
        assert!(rejected.errors[0].contains("/choice"));
        assert!(rejected.fields.contains("choice"));
    }

    #[test]
    fn reminder_requires_at_and_defaults_who() {
        let rejected = validate(&builtin("reminder"), &json!({}), NOW).unwrap_err();
        let accepted = validate(
            &builtin("reminder"),
            &json!({"at": "2027-01-10T06:00:00.9-03:00"}),
            NOW,
        )
        .unwrap();

        assert!(rejected.errors[0].contains("at"));
        assert_eq!(
            accepted,
            json!({"at": "2027-01-10T09:00:00Z", "who": "owner"})
        );
    }

    #[test]
    fn reminder_at_out_of_range_is_refused() {
        for at in ["9999-12-31T23:30:00-01:00", "9999-12-31T00:00:00Z"] {
            let rejected = validate(&builtin("reminder"), &json!({"at": at}), NOW).unwrap_err();

            assert!(rejected.errors[0].contains("at is out of range"), "{at}");
        }
    }

    #[test]
    fn reminder_at_before_year_one_is_refused() {
        for at in ["0000-06-01T00:00:00Z", "0001-01-01T00:00:00+01:00"] {
            let rejected = validate(&builtin("reminder"), &json!({"at": at}), NOW).unwrap_err();

            assert!(rejected.errors[0].contains("at is out of range"), "{at}");
        }
    }

    #[test]
    fn reminder_at_keeps_the_storable_edges() {
        for at in ["0001-01-01T00:00:00Z", "9999-12-30T00:00:00Z"] {
            let accepted = validate(&builtin("reminder"), &json!({"at": at}), NOW).unwrap();

            assert_eq!(accepted["at"], at);
        }
    }

    #[test]
    fn test_run_times_are_stored_in_utc() {
        let data = json!({
            "mode": "manual",
            "started_at": "2026-12-21T10:00:00-23:59",
            "finished_at": "2026-12-21T10:30:00+23:59"
        });

        let accepted = validate(&builtin("test_run"), &data, NOW).unwrap();

        assert_eq!(accepted["started_at"], "2026-12-22T09:59:00Z");
        assert_eq!(accepted["finished_at"], "2026-12-20T10:31:00Z");
    }

    #[test]
    fn test_run_year_zero_is_refused() {
        let started = json!({"mode": "manual", "started_at": "0000-06-01T00:00:00Z"});
        let finished = json!({
            "mode": "manual",
            "started_at": "2026-12-21T10:00:00Z",
            "finished_at": "0000-06-01T00:00:00Z"
        });

        let started = validate(&builtin("test_run"), &started, NOW).unwrap_err();
        let finished = validate(&builtin("test_run"), &finished, NOW).unwrap_err();

        assert!(started.errors[0].contains("started_at is out of range"));
        assert!(finished.errors[0].contains("finished_at is out of range"));
    }

    #[test]
    fn log_occurred_at_is_stored_in_utc() {
        let data = json!({"occurred_at": "2026-12-14T18:30:00-23:59"});

        let accepted = validate(&builtin("log"), &data, NOW).unwrap();

        assert_eq!(accepted["occurred_at"], "2026-12-15T18:29:00Z");
    }

    #[test]
    fn test_run_requires_mode() {
        let rejected = validate(&builtin("test_run"), &json!({}), NOW).unwrap_err();
        let accepted = validate(&builtin("test_run"), &json!({"mode": "manual"}), NOW).unwrap();

        assert!(rejected.errors[0].contains("mode"));
        assert!(rejected.fields.contains("automated"));
        assert_eq!(
            accepted,
            json!({
                "mode": "manual",
                "started_at": "2026-12-15T10:00:00Z",
                "counts": {"passed": 0, "failed": 0, "skipped": 0},
                "cases": []
            })
        );
    }

    #[test]
    fn case_result_rejects_unknown() {
        let data = json!({"mode": "manual", "cases": [{"name": "a", "result": "flaky"}]});

        let rejected = validate(&builtin("test_run"), &data, NOW).unwrap_err();

        assert!(rejected.errors[0].contains("flaky"));
    }

    #[test]
    fn file_is_available() {
        let data = json!({"key": "a/b", "mime": "text/plain", "size": 12, "sha256": "0a"});

        let checked = check(&builtin("file"), &data, NOW).unwrap();

        assert_eq!(checked, data);
    }

    #[test]
    fn file_data_rejects_unknown_field() {
        let data =
            json!({"key": "a/b", "mime": "text/plain", "size": 12, "sha256": "0a", "name": "x"});

        let refused = check(&builtin("file"), &data, NOW).unwrap_err();

        assert!(matches!(refused, CoreError::InvalidData(invalid) if invalid.kind == "file"));
    }
}
