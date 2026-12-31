use crate::error::CoreError;
use crate::ids::RecordId;
use crate::kinds::{Recorder, TaskData, Who};
use crate::model::Category;
use crate::reminders;
use crate::report::stamp;
use crate::store::{Store, sql};
use crate::test_runs::{self, RunResult, RunSummary};
use sea_orm::{ConnectionTrait, DbErr, FromQueryResult};
use serde::Serialize;
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

const LIST_LIMIT: usize = 5;
const SHORT_LIMIT: usize = 600;
const SHORT_TITLE_LIMIT: usize = 80;
const MINIMAL_HANDOFF_LIMIT: usize = 160;
const HINT: &str = "... use get(project)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelLevel {
    Off,
    Minimal,
    Short,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Limited<T> {
    pub items: Vec<T>,
    pub more: u32,
}

impl<T> Default for Limited<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            more: 0,
        }
    }
}

impl<T> Limited<T> {
    pub fn new(mut all: Vec<T>) -> Self {
        let more = all.len().saturating_sub(LIST_LIMIT);
        all.truncate(LIST_LIMIT);
        Self {
            items: all,
            more: size(more),
        }
    }

    pub fn total(&self) -> u32 {
        size(self.items.len()).saturating_add(self.more)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Relation {
    pub kind: String,
    pub project: String,
    pub known_errors: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PinnedGroup {
    pub kind: String,
    pub titles: Limited<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanProgress {
    pub title: String,
    pub done: u32,
    pub total: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KindCounts {
    pub kind: String,
    pub open: u32,
    pub active: u32,
    pub done: u32,
    pub dropped: u32,
    pub uncategorised: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DueReminders {
    pub for_agents: Limited<String>,
    pub for_owner: u32,
}

impl DueReminders {
    fn total(&self) -> u32 {
        self.for_agents.total().saturating_add(self.for_owner)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Panel {
    pub project: String,
    pub status: Option<String>,
    pub status_line: Option<String>,
    pub relations: Limited<Relation>,
    pub pinned: Vec<PinnedGroup>,
    pub handoff: Option<String>,
    pub overdue: Limited<String>,
    pub waiting_on_owner: Limited<String>,
    pub open_errors: Limited<String>,
    pub plans: Limited<PlanProgress>,
    pub counts: Vec<KindCounts>,
    pub latest_run: Option<RunSummary>,
    pub flaky: Limited<String>,
    pub due_reminders: DueReminders,
    pub attention: u32,
}

#[derive(FromQueryResult)]
struct HeadRow {
    title: Option<String>,
    status: Option<String>,
    status_line: Option<String>,
}

#[derive(FromQueryResult)]
struct RelationRow {
    kind: String,
    title: Option<String>,
    known_errors: i64,
}

#[derive(FromQueryResult)]
struct TitledRow {
    kind: String,
    title: String,
}

#[derive(FromQueryResult)]
struct TaskRow {
    id: Uuid,
    title: String,
    data: Value,
}

#[derive(FromQueryResult)]
struct PlanRow {
    title: String,
    body: String,
}

#[derive(FromQueryResult)]
struct CountRow {
    kind: String,
    category: Option<Category>,
    count: i64,
}

pub(crate) async fn project_title<C: ConnectionTrait>(
    db: &C,
    project: RecordId,
) -> Result<String, CoreError> {
    let head = head(db, project).await?;
    Ok(head.title.unwrap_or_default())
}

async fn head<C: ConnectionTrait>(db: &C, project: RecordId) -> Result<HeadRow, CoreError> {
    HeadRow::find_by_statement(sql(
        "SELECT c.title, c.status, v.data->>'status_line' AS status_line
         FROM record_current c
         JOIN records r ON r.id = c.record_id
         JOIN record_versions v ON v.id = r.current_version_id
         WHERE c.record_id = $1 AND c.kind = 'project'",
        vec![Uuid::from(project).into()],
    ))
    .one(db)
    .await?
    .ok_or(CoreError::NotFound(project))
}

fn size(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn count(value: i64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn json_error(error: serde_json::Error) -> CoreError {
    DbErr::Json(error.to_string()).into()
}

impl Store {
    pub async fn panel(
        &self,
        project: RecordId,
        session: Option<&str>,
    ) -> Result<Panel, CoreError> {
        let now = (self.clock)();
        let head = head(&self.db, project).await?;
        let (tasks, errors) = (
            self.open_tasks(project, now).await?,
            self.open_errors(project).await?,
        );
        let latest_run = test_runs::latest(&self.db, project).await?;
        let flaky = test_runs::flaky(&self.db, project, now).await?;
        let failed_run = latest_run.as_ref().is_some_and(|run| {
            run.result == Some(RunResult::Failed) && run.recorded_by != Some(Recorder::Hook)
        });
        let due_reminders = self.due_reminders(project, now).await?;
        let attention = tasks.attention
            + size(errors.len())
            + u32::from(failed_run)
            + due_reminders.for_agents.total();
        Ok(Panel {
            project: head.title.unwrap_or_default(),
            status: head.status,
            status_line: head.status_line,
            relations: self.relations(project).await?,
            pinned: self.pinned(project).await?,
            handoff: self.handoff(project, session).await?,
            overdue: Limited::new(tasks.overdue),
            waiting_on_owner: Limited::new(tasks.waiting_on_owner),
            open_errors: Limited::new(errors),
            plans: self.plans(project).await?,
            counts: self.counts(project).await?,
            latest_run,
            flaky: Limited::new(
                flaky
                    .into_iter()
                    .map(|case| {
                        format!(
                            "{} failed in {} of the last {} runs",
                            case.case, case.failed, case.runs
                        )
                    })
                    .collect(),
            ),
            due_reminders,
            attention,
        })
    }

    async fn due_reminders(
        &self,
        project: RecordId,
        now: OffsetDateTime,
    ) -> Result<DueReminders, CoreError> {
        let due = reminders::due(&self.db, Some(project), now).await?;
        let (owner, agents): (Vec<_>, Vec<_>) = due
            .into_iter()
            .partition(|reminder| reminder.who == Who::Owner);
        Ok(DueReminders {
            for_agents: Limited::new(agents.into_iter().map(|reminder| reminder.title).collect()),
            for_owner: size(owner.len()),
        })
    }

    async fn relations(&self, project: RecordId) -> Result<Limited<Relation>, CoreError> {
        let rows = RelationRow::find_by_statement(sql(
            "SELECT l.kind, t.title,
                    (SELECT count(*) FROM record_current e
                     WHERE e.project = t.record_id AND e.kind = 'error') AS known_errors
             FROM links l JOIN record_current t ON t.record_id = l.to_id
             WHERE l.from_id = $1 AND t.kind = 'project'
               AND l.kind IN ('uses', 'copy_of', 'part_of')
             ORDER BY l.kind, t.title",
            vec![Uuid::from(project).into()],
        ))
        .all(&self.db)
        .await?;
        Ok(Limited::new(
            rows.into_iter()
                .map(|row| Relation {
                    kind: row.kind,
                    project: row.title.unwrap_or_default(),
                    known_errors: count(row.known_errors),
                })
                .collect(),
        ))
    }

    async fn pinned(&self, project: RecordId) -> Result<Vec<PinnedGroup>, CoreError> {
        let rows = TitledRow::find_by_statement(sql(
            "SELECT c.kind, COALESCE(c.title, c.name, '(untitled)') AS title
             FROM record_current c
             WHERE c.project = $1 AND c.pinned
             ORDER BY c.kind, c.updated_at DESC, c.record_id",
            vec![Uuid::from(project).into()],
        ))
        .all(&self.db)
        .await?;
        let mut groups: Vec<(String, Vec<String>)> = Vec::new();
        for row in rows {
            match groups.last_mut() {
                Some((kind, titles)) if *kind == row.kind => titles.push(row.title),
                _ => groups.push((row.kind, vec![row.title])),
            }
        }
        Ok(groups
            .into_iter()
            .map(|(kind, titles)| PinnedGroup {
                kind,
                titles: Limited::new(titles),
            })
            .collect())
    }

    async fn handoff(
        &self,
        project: RecordId,
        session: Option<&str>,
    ) -> Result<Option<String>, CoreError> {
        let row = self
            .db
            .query_one_raw(sql(
                "SELECT v.body
                 FROM records r
                 JOIN record_current c ON c.record_id = r.id
                 JOIN record_versions v ON v.id = r.current_version_id
                 WHERE c.project = $1 AND c.kind = 'session' AND btrim(v.body) <> ''
                   AND ($2::text IS NULL OR r.claude_session IS DISTINCT FROM $2)
                 ORDER BY c.updated_at DESC, r.id DESC
                 LIMIT 1",
                vec![
                    Uuid::from(project).into(),
                    session.map(str::to_string).into(),
                ],
            ))
            .await?;
        Ok(row.map(|row| row.try_get_by_index(0)).transpose()?)
    }

    async fn open_tasks(
        &self,
        project: RecordId,
        now: OffsetDateTime,
    ) -> Result<OpenTasks, CoreError> {
        let rows = TaskRow::find_by_statement(sql(
            "SELECT r.id, COALESCE(c.title, c.name, '(untitled)') AS title, v.data
             FROM record_current c
             JOIN records r ON r.id = c.record_id
             JOIN record_versions v ON v.id = r.current_version_id
             WHERE c.project = $1 AND c.kind = 'task' AND c.category IN ('open', 'active')
             ORDER BY r.created_at, r.id",
            vec![Uuid::from(project).into()],
        ))
        .all(&self.db)
        .await?;
        let mut tasks = Vec::new();
        for row in rows {
            let data: TaskData = serde_json::from_value(row.data).map_err(json_error)?;
            tasks.push((row.id, row.title, data));
        }
        tasks.sort_by_key(|(_, _, data)| (data.due_at.is_none(), data.due_at));
        let mut open = OpenTasks::default();
        let mut flagged = Vec::new();
        for (id, title, data) in tasks {
            let late = data.due_at.is_some_and(|due| due < now);
            let owned = data.who == Who::Owner;
            if late || owned {
                flagged.push(id);
            }
            if late {
                open.overdue.push(title.clone());
            }
            if owned {
                open.waiting_on_owner.push(title);
            }
        }
        open.attention = size(flagged.len());
        Ok(open)
    }

    async fn open_errors(&self, project: RecordId) -> Result<Vec<String>, CoreError> {
        let rows = TitledRow::find_by_statement(sql(
            "SELECT c.kind, COALESCE(c.title, c.name, '(untitled)') AS title
             FROM record_current c JOIN records r ON r.id = c.record_id
             WHERE c.project = $1 AND c.kind = 'error' AND c.category = 'open'
             ORDER BY r.created_at, r.id",
            vec![Uuid::from(project).into()],
        ))
        .all(&self.db)
        .await?;
        Ok(rows.into_iter().map(|row| row.title).collect())
    }

    async fn plans(&self, project: RecordId) -> Result<Limited<PlanProgress>, CoreError> {
        let rows = PlanRow::find_by_statement(sql(
            "SELECT COALESCE(c.title, c.name, '(untitled)') AS title, v.body
             FROM record_current c
             JOIN records r ON r.id = c.record_id
             JOIN record_versions v ON v.id = r.current_version_id
             WHERE c.project = $1 AND c.kind = 'document' AND c.type = 'plan'
               AND c.category IS DISTINCT FROM 'dropped'
             ORDER BY c.updated_at DESC, r.id",
            vec![Uuid::from(project).into()],
        ))
        .all(&self.db)
        .await?;
        Ok(Limited::new(
            rows.into_iter()
                .filter_map(|row| progress(row.title, &row.body))
                .collect(),
        ))
    }

    async fn counts(&self, project: RecordId) -> Result<Vec<KindCounts>, CoreError> {
        let rows = CountRow::find_by_statement(sql(
            "SELECT c.kind, c.category::text AS category, count(*) AS count
             FROM record_current c
             WHERE c.project = $1 AND c.kind NOT IN ('comment', 'folder')
             GROUP BY c.kind, c.category
             ORDER BY c.kind",
            vec![Uuid::from(project).into()],
        ))
        .all(&self.db)
        .await?;
        let mut counts: Vec<KindCounts> = Vec::new();
        for row in rows {
            if counts.last().is_none_or(|last| last.kind != row.kind) {
                counts.push(KindCounts {
                    kind: row.kind.clone(),
                    open: 0,
                    active: 0,
                    done: 0,
                    dropped: 0,
                    uncategorised: 0,
                });
            }
            let Some(last) = counts.last_mut() else {
                continue;
            };
            let slot = match row.category {
                Some(Category::Open) => &mut last.open,
                Some(Category::Active) => &mut last.active,
                Some(Category::Done) => &mut last.done,
                Some(Category::Dropped) => &mut last.dropped,
                None => &mut last.uncategorised,
            };
            *slot = count(row.count);
        }
        Ok(counts)
    }
}

#[derive(Default)]
struct OpenTasks {
    overdue: Vec<String>,
    waiting_on_owner: Vec<String>,
    attention: u32,
}

fn progress(title: String, body: &str) -> Option<PlanProgress> {
    let (mut done, mut total) = (0, 0);
    for line in body.lines().map(str::trim_start) {
        if line.starts_with("- [ ]") {
            total += 1;
        }
        if line.starts_with("- [x]") || line.starts_with("- [X]") {
            total += 1;
            done += 1;
        }
    }
    (total > 0).then_some(PlanProgress { title, done, total })
}

fn first_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

fn cut(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let keep = limit.saturating_sub(3);
    let head: String = text.chars().take(keep).collect();
    format!("{}...", head.trim_end())
}

pub fn render(panel: &Panel, level: PanelLevel) -> String {
    match level {
        PanelLevel::Off => String::new(),
        PanelLevel::Minimal => minimal(panel),
        PanelLevel::Short => short(panel),
        PanelLevel::Full => full(panel),
    }
}

fn minimal(panel: &Panel) -> String {
    let handoff = panel
        .handoff
        .as_deref()
        .map(first_line)
        .filter(|line| !line.is_empty())
        .map_or_else(
            || "no handoff".to_string(),
            |line| cut(line, MINIMAL_HANDOFF_LIMIT),
        );
    format!(
        "{}: {handoff} | {} items need attention, use get(project)",
        panel.project, panel.attention
    )
}

fn status_text(panel: &Panel) -> Option<String> {
    let parts: Vec<&str> = [panel.status.as_deref(), panel.status_line.as_deref()]
        .into_iter()
        .flatten()
        .filter(|part| !part.trim().is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join(" - "))
}

fn short(panel: &Panel) -> String {
    let status = match status_text(panel) {
        Some(status) => format!("{}: {status}", panel.project),
        None => panel.project.clone(),
    };
    let handoff = panel
        .handoff
        .as_deref()
        .map(first_line)
        .filter(|line| !line.is_empty())
        .map(|line| format!("Handoff: {line}"));
    let counts: Vec<String> = [
        ("overdue tasks", panel.overdue.total()),
        ("waiting on owner", panel.waiting_on_owner.total()),
        ("open errors", panel.open_errors.total()),
    ]
    .into_iter()
    .filter(|(_, total)| *total > 0)
    .map(|(label, total)| format!("{label}: {total}"))
    .collect();
    let counts = (!counts.is_empty()).then(|| capitalise(&counts.join(", ")));
    let reminders = short_reminders(&panel.due_reminders);
    let last_run = panel.latest_run.as_ref().map(|run| {
        format!(
            "Last test run: {} at {}, {}",
            run.outcome(),
            stamp(run.started_at),
            cut(&run.title, SHORT_TITLE_LIMIT)
        )
    });
    let text = [Some(status), handoff, counts, reminders, last_run]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n");
    if text.chars().count() <= SHORT_LIMIT {
        return text;
    }
    let keep: String = text
        .chars()
        .take(SHORT_LIMIT - HINT.chars().count())
        .collect();
    format!("{}{HINT}", keep.trim_end())
}

fn short_reminders(due: &DueReminders) -> Option<String> {
    if due.total() == 0 {
        return None;
    }
    let head = format!(
        "Due reminders: {} ({} for you)",
        due.total(),
        due.for_agents.total()
    );
    if due.for_agents.items.is_empty() {
        return Some(head);
    }
    Some(format!("{head}: {}", due.for_agents.items.join(", ")))
}

fn capitalise(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn section(out: &mut String, heading: &str, lines: Vec<String>, more: u32) {
    if lines.is_empty() {
        return;
    }
    out.push_str(&format!("\n## {heading}\n"));
    for line in lines {
        out.push_str(&format!("- {line}\n"));
    }
    if more > 0 {
        out.push_str(&format!("+{more} more, use list\n"));
    }
}

fn titles(out: &mut String, heading: &str, list: &Limited<String>) {
    let heading = format!("{heading} ({})", list.total());
    section(out, &heading, list.items.clone(), list.more);
}

fn full(panel: &Panel) -> String {
    let mut out = format!("# {}\n", panel.project);
    if let Some(status) = status_text(panel) {
        out.push_str(&format!("Status: {status}\n"));
    }
    if let Some(handoff) = panel
        .handoff
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        out.push_str(&format!("\n## Handoff\n{}\n", handoff.trim()));
    }
    titles(&mut out, "Overdue tasks", &panel.overdue);
    titles(&mut out, "Waiting on owner", &panel.waiting_on_owner);
    titles(&mut out, "Open errors", &panel.open_errors);
    titles(&mut out, "Flaky tests", &panel.flaky);
    let mut reminders = panel.due_reminders.for_agents.items.clone();
    if panel.due_reminders.for_owner > 0 {
        reminders.push(format!("{} for the owner", panel.due_reminders.for_owner));
    }
    section(
        &mut out,
        &format!("Due reminders ({})", panel.due_reminders.total()),
        reminders,
        panel.due_reminders.for_agents.more,
    );
    section(
        &mut out,
        "Test runs",
        panel
            .latest_run
            .iter()
            .map(|run| format!("{}: {}", run.title, run.outcome()))
            .collect(),
        0,
    );
    section(
        &mut out,
        "Relations",
        panel.relations.items.iter().map(relation_line).collect(),
        panel.relations.more,
    );
    section(
        &mut out,
        "Plans",
        panel
            .plans
            .items
            .iter()
            .map(|plan| format!("plan {}: {} of {}", plan.title, plan.done, plan.total))
            .collect(),
        panel.plans.more,
    );
    let mut pinned = Vec::new();
    for group in &panel.pinned {
        for title in &group.titles.items {
            pinned.push(format!("{}: {title}", group.kind));
        }
        if group.titles.more > 0 {
            pinned.push(format!("{}: +{} more", group.kind, group.titles.more));
        }
    }
    section(&mut out, "Pinned", pinned, 0);
    section(
        &mut out,
        "Counts",
        panel.counts.iter().map(counts_line).collect(),
        0,
    );
    out
}

fn relation_line(relation: &Relation) -> String {
    let noun = if relation.known_errors == 1 {
        "error"
    } else {
        "errors"
    };
    format!(
        "{}: {} ({} known {noun})",
        relation.kind, relation.project, relation.known_errors
    )
}

fn counts_line(counts: &KindCounts) -> String {
    let parts: Vec<String> = [
        ("open", counts.open),
        ("active", counts.active),
        ("done", counts.done),
        ("dropped", counts.dropped),
    ]
    .into_iter()
    .filter(|(_, number)| *number > 0)
    .map(|(label, number)| format!("{number} {label}"))
    .collect();
    if !parts.is_empty() {
        return format!("{}: {}", counts.kind, parts.join(", "));
    }
    format!("{}: {}", counts.kind, counts.uncategorised)
}
