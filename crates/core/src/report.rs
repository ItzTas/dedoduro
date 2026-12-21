use crate::error::CoreError;
use crate::ids::RecordId;
use crate::model::{Category, Reference, Tag};
use crate::panel::project_title;
use crate::reminders::COMPLETED_ACTION;
use crate::store::{Query, Store, sql};
use crate::test_runs::{RunSummary, summarise};
use sea_orm::FromQueryResult;
use serde::Serialize;
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportFilter {
    pub tag: Option<Tag>,
    pub reference: Option<Reference>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportItem {
    pub id: RecordId,
    pub title: String,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportSession {
    pub id: RecordId,
    pub title: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub handoff: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub project: String,
    #[serde(with = "time::serde::rfc3339")]
    pub since: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub until: OffsetDateTime,
    pub sessions: Vec<ReportSession>,
    pub errors_opened: Vec<ReportItem>,
    pub errors_solved: Vec<ReportItem>,
    pub decisions: Vec<ReportItem>,
    pub tasks_done: Vec<ReportItem>,
    pub reminders_done: Vec<ReportItem>,
    pub test_runs: Vec<RunSummary>,
}

#[derive(FromQueryResult)]
struct RunRow {
    id: Uuid,
    title: Option<String>,
    status: Option<String>,
    data: serde_json::Value,
}

#[derive(FromQueryResult)]
struct Row {
    id: Uuid,
    title: Option<String>,
    at: OffsetDateTime,
    body: String,
}

struct Period<'a> {
    project: RecordId,
    since: OffsetDateTime,
    until: OffsetDateTime,
    filter: &'a ReportFilter,
}

impl Period<'_> {
    fn query(&self, kind: &str) -> Query {
        let mut query = Query::default();
        query.filter("r.project = {}", Uuid::from(self.project));
        query.filter("r.kind = {}", kind.to_string());
        if let Some(tag) = &self.filter.tag {
            query.tags(std::slice::from_ref(tag));
        }
        if let Some(reference) = &self.filter.reference {
            let kind = query.bind(reference.kind.clone());
            let value = query.bind(reference.value.clone());
            query.conditions.push(format!(
                "EXISTS (SELECT 1 FROM record_refs f WHERE f.record_id = c.record_id AND f.kind = {kind} AND f.value = {value})"
            ));
        }
        query
    }
}

const FROM: &str = "FROM records r
    JOIN record_current c ON c.record_id = r.id
    JOIN record_versions v ON v.id = r.current_version_id";

impl Store {
    pub async fn report(
        &self,
        project: RecordId,
        since: OffsetDateTime,
        until: OffsetDateTime,
        filter: Option<ReportFilter>,
    ) -> Result<Report, CoreError> {
        let filter = filter.unwrap_or_default();
        let period = Period {
            project,
            since,
            until,
            filter: &filter,
        };
        let title = project_title(&self.db, project).await?;
        let sessions = self.created(&period, "session", None).await?;
        Ok(Report {
            project: title,
            since,
            until,
            sessions: sessions
                .into_iter()
                .map(|row| ReportSession {
                    id: row.id.into(),
                    title: row.title,
                    at: row.at,
                    handoff: row.body,
                })
                .collect(),
            errors_opened: items(self.created(&period, "error", None).await?),
            errors_solved: items(self.reached(&period, "error", Category::Done).await?),
            decisions: items(self.created(&period, "document", Some("decision")).await?),
            tasks_done: items(self.reached(&period, "task", Category::Done).await?),
            reminders_done: self.reminders_done(&period).await?,
            test_runs: self.runs(&period).await?,
        })
    }

    async fn reminders_done(&self, period: &Period<'_>) -> Result<Vec<ReportItem>, CoreError> {
        let mut rows = self.reached(period, "reminder", Category::Done).await?;
        rows.extend(self.occurrences_completed(period).await?);
        rows.sort_by_key(|row| (row.at, row.id));
        Ok(items(rows))
    }

    async fn occurrences_completed(&self, period: &Period<'_>) -> Result<Vec<Row>, CoreError> {
        let mut query = period.query("reminder");
        query.filter("e.action = {}", COMPLETED_ACTION.to_string());
        query.filter("e.at >= {}", period.since);
        query.filter("e.at < {}", period.until);
        let statement = format!(
            "SELECT r.id, COALESCE(c.title, c.name) AS title, e.at, '' AS body
             {FROM} JOIN events e ON e.record_id = r.id
             WHERE {} ORDER BY e.at, r.id",
            query.sql()
        );
        Ok(Row::find_by_statement(sql(&statement, query.values))
            .all(&self.db)
            .await?)
    }

    async fn runs(&self, period: &Period<'_>) -> Result<Vec<RunSummary>, CoreError> {
        let mut query = period.query("test_run");
        query.filter("(v.data->>'started_at')::timestamptz >= {}", period.since);
        query.filter("(v.data->>'started_at')::timestamptz < {}", period.until);
        let statement = format!(
            "SELECT r.id, COALESCE(c.title, c.name) AS title, c.status, v.data
             {FROM} WHERE {} ORDER BY (v.data->>'started_at')::timestamptz, r.id",
            query.sql()
        );
        let rows = RunRow::find_by_statement(sql(&statement, query.values))
            .all(&self.db)
            .await?;
        rows.into_iter()
            .map(|row| summarise(row.id, row.title, row.status, row.data))
            .collect()
    }

    async fn created(
        &self,
        period: &Period<'_>,
        kind: &str,
        type_name: Option<&str>,
    ) -> Result<Vec<Row>, CoreError> {
        let mut query = period.query(kind);
        query.window(Some(period.since), Some(period.until));
        if let Some(type_name) = type_name {
            query.filter("c.type = {}", type_name.to_string());
        }
        let statement = format!(
            "SELECT r.id, COALESCE(c.title, c.name) AS title, r.created_at AS at, v.body
             {FROM} WHERE {} ORDER BY r.created_at, r.id",
            query.sql()
        );
        Ok(Row::find_by_statement(sql(&statement, query.values))
            .all(&self.db)
            .await?)
    }

    async fn reached(
        &self,
        period: &Period<'_>,
        kind: &str,
        category: Category,
    ) -> Result<Vec<Row>, CoreError> {
        let mut query = period.query(kind);
        query.filter("rv.created_at >= {}", period.since);
        query.filter("rv.created_at < {}", period.until);
        query.filter(
            "EXISTS (SELECT 1 FROM statuses s WHERE s.kind = r.kind AND s.name = rv.status
                 AND s.category = {}::status_category AND (s.project IS NULL OR s.project = r.project))",
            category,
        );
        let statement = format!(
            "SELECT r.id, COALESCE(c.title, c.name) AS title, max(rv.created_at) AS at, '' AS body
             {FROM} JOIN record_versions rv ON rv.record_id = r.id
             WHERE {} GROUP BY r.id, c.title, c.name ORDER BY at, r.id",
            query.sql()
        );
        Ok(Row::find_by_statement(sql(&statement, query.values))
            .all(&self.db)
            .await?)
    }
}

fn items(rows: Vec<Row>) -> Vec<ReportItem> {
    rows.into_iter()
        .map(|row| ReportItem {
            id: row.id.into(),
            title: row.title.unwrap_or_else(|| "(untitled)".to_string()),
            at: row.at,
        })
        .collect()
}

fn first_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

impl Report {
    fn is_empty(&self) -> bool {
        self.sessions.is_empty()
            && self.errors_opened.is_empty()
            && self.errors_solved.is_empty()
            && self.decisions.is_empty()
            && self.tasks_done.is_empty()
            && self.reminders_done.is_empty()
            && self.test_runs.is_empty()
    }
}

fn stamp(at: OffsetDateTime) -> String {
    format!("{} {:02}:{:02}", at.date(), at.hour(), at.minute())
}

fn list(out: &mut String, heading: &str, items: &[ReportItem]) {
    if items.is_empty() {
        return;
    }
    out.push_str(&format!("\n## {heading}\n"));
    for item in items {
        out.push_str(&format!("- {}: {}\n", stamp(item.at), item.title));
    }
}

pub fn render_markdown(report: &Report) -> String {
    let mut out = format!(
        "# Report: {}\nPeriod: {} to {}\n",
        report.project,
        stamp(report.since),
        stamp(report.until)
    );
    if !report.sessions.is_empty() {
        out.push_str("\n## Sessions\n");
    }
    for session in &report.sessions {
        let title = session
            .title
            .as_deref()
            .filter(|title| !title.trim().is_empty())
            .or_else(|| first_line(&session.handoff))
            .map(|title| format!(": {title}"))
            .unwrap_or_default();
        out.push_str(&format!("- {}{title}\n", stamp(session.at)));
        for line in session
            .handoff
            .lines()
            .filter(|line| !line.trim().is_empty())
        {
            out.push_str(&format!("  {}\n", line.trim_end()));
        }
    }
    list(&mut out, "Errors opened", &report.errors_opened);
    list(&mut out, "Errors solved", &report.errors_solved);
    list(&mut out, "Decisions", &report.decisions);
    list(&mut out, "Tasks done", &report.tasks_done);
    list(&mut out, "Reminders done", &report.reminders_done);
    if !report.test_runs.is_empty() {
        out.push_str("\n## Test runs\n");
    }
    for run in &report.test_runs {
        out.push_str(&format!(
            "- {}: {}: {}\n",
            stamp(run.started_at),
            run.title,
            run.outcome()
        ));
    }
    if report.is_empty() {
        out.push_str("\nNothing recorded in this period.\n");
    }
    out
}
