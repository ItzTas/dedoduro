use crate::error::CoreError;
use crate::ids::RecordId;
use crate::kinds::{Case, CaseResult, Mode, Recorder, TestRunData};
pub use crate::kinds::{Counts, RunResult};
use crate::model::{Category, Reference};
use crate::store::{Writer, sql};
use sea_orm::{ConnectionTrait, DbErr, FromQueryResult};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use time::OffsetDateTime;
use uuid::Uuid;

const FLAKY_WINDOW: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunSummary {
    pub id: RecordId,
    pub title: String,
    pub result: Option<RunResult>,
    pub counts: Counts,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_by: Option<Recorder>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    pub finished_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Flaky {
    pub case: String,
    pub failed: u32,
    pub runs: u32,
}

#[derive(FromQueryResult)]
struct RunRow {
    id: Uuid,
    title: Option<String>,
    status: Option<String>,
    data: Value,
}

#[derive(FromQueryResult)]
struct GroupedRow {
    data: Value,
    procedure: Option<Uuid>,
}

impl RunSummary {
    pub fn outcome(&self) -> String {
        let Some(result) = self.result else {
            return self.status.clone();
        };
        let name = match result {
            RunResult::Passed => "passed",
            RunResult::Failed => "failed",
            RunResult::Partial => "partial",
        };
        let counts: Vec<String> = [
            (self.counts.failed, "failed"),
            (self.counts.passed, "passed"),
            (self.counts.skipped, "skipped"),
        ]
        .into_iter()
        .filter(|(number, _)| *number > 0)
        .map(|(number, label)| format!("{number} {label}"))
        .collect();
        if counts.is_empty() {
            return name.to_string();
        }
        format!("{name} ({})", counts.join(", "))
    }
}

fn count_cases(cases: &[Case]) -> Counts {
    let mut counts = Counts::default();
    for case in cases {
        let slot = match case.result {
            CaseResult::Passed => &mut counts.passed,
            CaseResult::Failed => &mut counts.failed,
            CaseResult::Skipped => &mut counts.skipped,
        };
        *slot = slot.saturating_add(1);
    }
    counts
}

pub fn settle(mut data: TestRunData, category: Category, now: OffsetDateTime) -> TestRunData {
    match data.mode {
        Mode::Manual => data.counts = count_cases(&data.cases),
        Mode::Automated => {
            if data.counts == Counts::default() {
                data.counts = count_cases(&data.cases);
            }
            data.cases.retain(|case| case.result == CaseResult::Failed);
        }
    }
    let finished = matches!(category, Category::Done | Category::Dropped);
    if finished && data.finished_at.is_none() {
        data.finished_at = Some(now);
    }
    if category == Category::Done && data.result.is_none() {
        data.result = Some(if data.counts.failed > 0 {
            RunResult::Failed
        } else {
            RunResult::Passed
        });
    }
    data
}

fn json_error(error: serde_json::Error) -> CoreError {
    DbErr::Json(error.to_string()).into()
}

pub(crate) fn settle_value(
    data: &Value,
    category: Option<Category>,
    now: OffsetDateTime,
) -> Result<Value, CoreError> {
    let parsed: TestRunData = serde_json::from_value(data.clone()).map_err(json_error)?;
    let settled = settle(parsed, category.unwrap_or(Category::Open), now);
    serde_json::to_value(settled).map_err(json_error)
}

pub(crate) async fn rewrite_case_refs(
    writer: &Writer,
    record: Uuid,
    data: &Value,
) -> Result<(), CoreError> {
    let parsed: TestRunData = serde_json::from_value(data.clone()).map_err(json_error)?;
    writer
        .txn
        .execute_raw(sql(
            "DELETE FROM record_refs WHERE record_id = $1 AND from_case",
            vec![record.into()],
        ))
        .await?;
    let refs = parsed.cases.iter().flat_map(|case| &case.refs);
    for Reference { kind, value, extra } in refs {
        writer
            .txn
            .execute_raw(sql(
                "INSERT INTO record_refs (record_id, kind, value, extra, from_case) VALUES ($1, $2, $3, $4, true)
                 ON CONFLICT (record_id, kind, value) DO NOTHING",
                vec![
                    record.into(),
                    kind.clone().into(),
                    value.clone().into(),
                    extra.clone().into(),
                ],
            ))
            .await?;
    }
    Ok(())
}

pub(crate) fn summarise(
    id: Uuid,
    title: Option<String>,
    status: Option<String>,
    data: Value,
) -> Result<RunSummary, CoreError> {
    let parsed: TestRunData = serde_json::from_value(data).map_err(json_error)?;
    Ok(RunSummary {
        id: id.into(),
        title: title.unwrap_or_else(|| "(untitled)".to_string()),
        result: parsed.result,
        counts: parsed.counts,
        recorded_by: parsed.recorded_by,
        finished_at: parsed.finished_at,
        started_at: parsed.started_at,
        status: status.unwrap_or_default(),
    })
}

pub async fn latest<C: ConnectionTrait>(
    db: &C,
    project: RecordId,
) -> Result<Option<RunSummary>, CoreError> {
    let row = RunRow::find_by_statement(sql(
        "SELECT r.id, COALESCE(c.title, c.name) AS title, c.status, v.data
         FROM record_current c
         JOIN records r ON r.id = c.record_id
         JOIN record_versions v ON v.id = r.current_version_id
         WHERE c.project = $1 AND c.kind = 'test_run'
         ORDER BY (v.data->>'started_at')::timestamptz DESC, r.id DESC
         LIMIT 1",
        vec![Uuid::from(project).into()],
    ))
    .one(db)
    .await?;
    row.map(|row| summarise(row.id, row.title, row.status, row.data))
        .transpose()
}

pub async fn flaky<C: ConnectionTrait>(
    db: &C,
    project: RecordId,
    now: OffsetDateTime,
) -> Result<Vec<Flaky>, CoreError> {
    let rows = GroupedRow::find_by_statement(sql(
        "SELECT v.data,
                (SELECT l.to_id FROM links l
                 WHERE l.from_id = r.id AND l.kind = 'executes'
                 ORDER BY l.created_at, l.id LIMIT 1) AS procedure
         FROM record_current c
         JOIN records r ON r.id = c.record_id
         JOIN record_versions v ON v.id = r.current_version_id
         WHERE c.project = $1 AND c.kind = 'test_run' AND c.category = 'done'::status_category
           AND v.data->>'recorded_by' IS NULL
           AND (v.data->>'started_at')::timestamptz <= $2",
        vec![Uuid::from(project).into(), now.into()],
    ))
    .all(db)
    .await?;
    let mut groups: BTreeMap<String, Vec<TestRunData>> = BTreeMap::new();
    for row in rows {
        let data: TestRunData = serde_json::from_value(row.data).map_err(json_error)?;
        let key = row
            .procedure
            .map(|id| id.to_string())
            .or_else(|| data.command.clone());
        if let Some(key) = key {
            groups.entry(key).or_default().push(data);
        }
    }
    let mut found = Vec::new();
    for mut runs in groups.into_values() {
        runs.sort_by_key(|run| std::cmp::Reverse(run.started_at));
        runs.truncate(FLAKY_WINDOW);
        found.extend(flaky_in(&runs));
    }
    found.sort_by(|left, right| {
        right
            .failed
            .cmp(&left.failed)
            .then_with(|| left.case.cmp(&right.case))
    });
    Ok(found)
}

fn flaky_in(runs: &[TestRunData]) -> Vec<Flaky> {
    if runs.len() < 2 {
        return Vec::new();
    }
    let failures: Vec<BTreeSet<&str>> = runs
        .iter()
        .map(|run| {
            run.cases
                .iter()
                .filter(|case| case.result == CaseResult::Failed)
                .map(|case| case.name.as_str())
                .collect()
        })
        .collect();
    let names: BTreeSet<&str> = failures.iter().flatten().copied().collect();
    let total = u32::try_from(runs.len()).unwrap_or(u32::MAX);
    names
        .into_iter()
        .filter_map(|name| {
            let failed = u32::try_from(failures.iter().filter(|set| set.contains(name)).count())
                .unwrap_or(u32::MAX);
            (failed < total).then(|| Flaky {
                case: name.to_string(),
                failed,
                runs: total,
            })
        })
        .collect()
}
