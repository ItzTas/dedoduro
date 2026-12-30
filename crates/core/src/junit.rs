use crate::kinds::{Case, CaseResult, Counts, Mode, RunResult, TestRunData};
use junit_parser::{TestStatus, TestSuite, TimeStamp};
use regex::Regex;
use std::io::Cursor;
use std::sync::LazyLock;
use time::{Duration, OffsetDateTime};

const MESSAGE_CHARS: usize = 500;

static NAIVE_TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(\btimestamp\s*=\s*["'])(\d{4}-\d{2}-\d{2}[Tt ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?)(["'])"#,
    )
    .expect("the timestamp pattern is valid")
});

#[derive(Debug, thiserror::Error)]
pub enum JunitError {
    #[error("malformed JUnit XML: {0}")]
    Malformed(String),
}

fn malformed(error: junit_parser::Error) -> JunitError {
    match error {
        junit_parser::Error::UnexpectedEndOfFile(element) => {
            JunitError::Malformed(format!("the file ends inside a <{element}> element"))
        }
        junit_parser::Error::JiffParseError(error) => {
            JunitError::Malformed(format!("a timestamp attribute is not valid: {error}"))
        }
        other => JunitError::Malformed(other.to_string()),
    }
}

fn instant(stamp: &TimeStamp) -> Result<OffsetDateTime, JunitError> {
    let nanos = stamp.as_nanosecond();
    OffsetDateTime::from_unix_timestamp_nanos(nanos)
        .map_err(|error| JunitError::Malformed(format!("a timestamp is out of range: {error}")))
}

fn earliest(suites: &[TestSuite]) -> Result<Option<OffsetDateTime>, JunitError> {
    let mut found: Option<OffsetDateTime> = None;
    for suite in suites {
        let own = suite.timestamp.as_ref().map(instant).transpose()?;
        let nested = earliest(&suite.suites)?;
        for candidate in [own, nested].into_iter().flatten() {
            found = Some(found.map_or(candidate, |current| current.min(candidate)));
        }
    }
    Ok(found)
}

fn seconds(value: f64) -> Duration {
    if !value.is_finite() || value <= 0.0 {
        return Duration::ZERO;
    }
    Duration::milliseconds((value * 1000.0).round() as i64)
}

fn cut(text: &str) -> String {
    text.chars().take(MESSAGE_CHARS).collect()
}

fn message(attribute: &str, text: &str) -> Option<String> {
    if !attribute.trim().is_empty() {
        return Some(cut(attribute));
    }
    let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    Some(cut(line))
}

fn collect(suites: &[TestSuite], counts: &mut Counts, failed: &mut Vec<Case>) {
    for suite in suites {
        for case in &suite.cases {
            let reason = match &case.status {
                TestStatus::Success => {
                    counts.passed += 1;
                    continue;
                }
                TestStatus::Skipped(_) => {
                    counts.skipped += 1;
                    continue;
                }
                TestStatus::Failure(failure) => message(&failure.message, &failure.text),
                TestStatus::Error(error) => message(&error.message, &error.text),
            };
            counts.failed += 1;
            failed.push(Case {
                name: case.name.clone(),
                result: CaseResult::Failed,
                message: reason,
                refs: Vec::new(),
            });
        }
        collect(&suite.suites, counts, failed);
    }
}

pub fn import(xml: &str, now: OffsetDateTime) -> Result<TestRunData, JunitError> {
    let zoned = NAIVE_TIMESTAMP.replace_all(xml, "${1}${2}Z${3}");
    let report = junit_parser::from_reader(Cursor::new(zoned.as_bytes())).map_err(malformed)?;
    let started_at = match earliest(&report.suites)? {
        Some(found) => found,
        None => match &report.timestamp {
            Some(stamp) => instant(stamp)?,
            None => now,
        },
    };
    let total = match report.time > 0.0 {
        true => report.time,
        false => report.suites.iter().map(|suite| suite.time).sum(),
    };
    let mut counts = Counts::default();
    let mut cases = Vec::new();
    collect(&report.suites, &mut counts, &mut cases);
    let result = match counts.failed > 0 {
        true => RunResult::Failed,
        false => RunResult::Passed,
    };
    let finished_at = started_at
        .checked_add(seconds(total))
        .ok_or_else(|| JunitError::Malformed("a duration is out of range".to_string()))?;
    Ok(TestRunData {
        mode: Mode::Automated,
        recorded_by: None,
        result: Some(result),
        command: None,
        environment: None,
        started_at,
        finished_at: Some(finished_at),
        counts,
        cases,
    })
}
