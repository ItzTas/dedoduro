mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dedoduro_core::clock::Clock;
use dedoduro_core::ids::{RecordId, TokenId};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{Author, CallContext, NewRecord, ProjectArg, Reference, VersionPatch};
use dedoduro_core::panel::{Limited, Panel, PanelLevel, render};
use dedoduro_core::report::{Report, ReportFilter, ReportSession, render_markdown};
use dedoduro_core::store::{LinkChange, Store, StoreConfig};
use dedoduro_core::test_runs::{Counts, RunResult, RunSummary};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::{Value, json};
use support::TestDb;
use time::OffsetDateTime;
use time::macros::datetime;

const BASE: OffsetDateTime = datetime!(2026-12-15 10:00 UTC);

struct Fixture {
    _db: TestDb,
    store: Store,
    seconds: Arc<AtomicI64>,
    project: RecordId,
}

impl Fixture {
    fn at(&self, offset: time::Duration) {
        self.seconds.store(offset.whole_seconds(), Ordering::SeqCst);
    }

    async fn add(&self, value: Value) -> RecordId {
        let record: NewRecord = serde_json::from_value(value).unwrap();
        self.store.add(&ctx(), record).await.unwrap().id
    }

    async fn in_project(&self, mut value: Value) -> RecordId {
        value["project"] = json!(self.project.to_string());
        self.add(value).await
    }

    async fn task(&self, title: &str, status: &str, due: &str, who: &str) -> RecordId {
        self.in_project(json!({
            "kind": "task", "title": title, "status": status,
            "data": {"due_at": due, "who": who}
        }))
        .await
    }

    async fn session(&self, claude: &str, body: &str) -> RecordId {
        let id = self
            .in_project(json!({
                "kind": "session", "body": body,
                "data": {"started_at": "2026-12-15T10:00:00Z"}
            }))
            .await;
        self.set_claude_session(id, claude).await;
        id
    }

    async fn set_claude_session(&self, id: RecordId, claude: &str) {
        self._db
            .connection()
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "UPDATE records SET claude_session = $1 WHERE id = $2",
                vec![claude.into(), uuid::Uuid::from(id).into()],
            ))
            .await
            .unwrap();
    }

    async fn edit(&self, id: RecordId, patch: Value) {
        let view = self.store.get(id).await.unwrap();
        let patch: VersionPatch = serde_json::from_value(patch).unwrap();
        self.store
            .edit(&ctx(), id, view.version.id, patch)
            .await
            .unwrap();
    }

    async fn panel(&self, session: Option<&str>) -> Panel {
        self.store.panel(self.project, session).await.unwrap()
    }
}

fn ctx() -> CallContext {
    CallContext {
        author: Author {
            token: "01939a4e-0000-7000-8000-000000000001"
                .parse::<TokenId>()
                .unwrap(),
            label: "laptop".to_string(),
            session: Some("session-1".to_string()),
            agent: Some("claude-code".to_string()),
        },
        cwd: None,
        git_remote: None,
        project: ProjectArg::None,
    }
}

async fn fixture() -> Option<Fixture> {
    let db = support::database().await?;
    migrate(db.connection()).await.unwrap();
    let seconds = Arc::new(AtomicI64::new(0));
    let clock: Clock = {
        let seconds = Arc::clone(&seconds);
        Arc::new(move || BASE + time::Duration::seconds(seconds.load(Ordering::SeqCst)))
    };
    let store = Store::new(db.connection().clone(), clock, StoreConfig::default());
    let project: NewRecord = serde_json::from_value(json!({
        "kind": "project", "project": "none", "title": "alpha", "status": "ongoing",
        "data": {"status_line": "v2 deploy in progress"}
    }))
    .unwrap();
    let project = store.add(&ctx(), project).await.unwrap().id;
    Some(Fixture {
        _db: db,
        store,
        seconds,
        project,
    })
}

fn limited(titles: &[&str]) -> Limited<String> {
    Limited::new(titles.iter().map(|title| title.to_string()).collect())
}

fn full_panel() -> Panel {
    Panel {
        project: "alpha".to_string(),
        status: Some("ongoing".to_string()),
        status_line: Some("v2 deploy in progress".to_string()),
        handoff: Some("\n  schema migrated, next: dedo tree  \nmore detail".to_string()),
        overdue: limited(&["one", "two"]),
        waiting_on_owner: limited(&["approve"]),
        open_errors: limited(&["linker"]),
        attention: 4,
        ..Panel::default()
    }
}

#[test]
fn minimal_is_one_line() {
    let line = render(&full_panel(), PanelLevel::Minimal);

    assert_eq!(
        line,
        "alpha: schema migrated, next: dedo tree | 4 items need attention, use get(project)"
    );
}

#[test]
fn short_is_cut_at_600_chars_with_hint() {
    let panel = Panel {
        handoff: Some("ã".repeat(900)),
        ..full_panel()
    };

    let text = render(&panel, PanelLevel::Short);

    assert_eq!(text.chars().count(), 600);
    assert!(text.ends_with("... use get(project)"));
    let fits = render(&full_panel(), PanelLevel::Short);
    assert_eq!(
        fits,
        "alpha: ongoing - v2 deploy in progress\n\
         Handoff: schema migrated, next: dedo tree\n\
         Overdue tasks: 2, waiting on owner: 1, open errors: 1"
    );
}

#[test]
fn short_ends_with_the_last_test_run() {
    let run = |result, status: &str, counts| RunSummary {
        id: RecordId::new(),
        title: "cargo test on local".to_string(),
        result,
        counts,
        recorded_by: None,
        finished_at: None,
        started_at: BASE,
        status: status.to_string(),
    };
    let lines = [
        (
            run(
                Some(RunResult::Failed),
                "finished",
                Counts {
                    passed: 120,
                    failed: 3,
                    skipped: 2,
                },
            ),
            "\nLast test run: failed (3 failed, 120 passed, 2 skipped) at 2026-12-15 10:00, cargo test on local",
        ),
        (
            run(
                Some(RunResult::Passed),
                "finished",
                Counts {
                    passed: 120,
                    failed: 0,
                    skipped: 0,
                },
            ),
            "\nLast test run: passed (120 passed) at 2026-12-15 10:00, cargo test on local",
        ),
        (
            run(None, "running", Counts::default()),
            "\nLast test run: running at 2026-12-15 10:00, cargo test on local",
        ),
    ];

    for (latest_run, line) in lines {
        let panel = Panel {
            latest_run: Some(latest_run),
            ..full_panel()
        };

        assert!(render(&panel, PanelLevel::Short).ends_with(line));
    }
}

#[test]
fn short_cuts_the_title_of_the_last_run_and_keeps_its_outcome() {
    let run = RunSummary {
        id: RecordId::new(),
        title: format!("cargo test {}", "é".repeat(289)),
        result: Some(RunResult::Failed),
        counts: Counts::default(),
        recorded_by: None,
        finished_at: None,
        started_at: BASE,
        status: "finished".to_string(),
    };
    let roomy = Panel {
        latest_run: Some(run.clone()),
        ..full_panel()
    };
    let crowded = Panel {
        handoff: Some("ã".repeat(400)),
        latest_run: Some(run),
        ..full_panel()
    };

    let roomy = render(&roomy, PanelLevel::Short);
    let crowded = render(&crowded, PanelLevel::Short);

    let cut = format!(
        "\nLast test run: failed at 2026-12-15 10:00, cargo test {}...",
        "é".repeat(66)
    );
    assert!(roomy.ends_with(&cut), "{roomy}");
    assert_eq!(crowded.chars().count(), 600);
    assert!(
        crowded.contains("\nLast test run: failed at 2026-12-15 10:00, cargo test é"),
        "{crowded}"
    );
    assert!(crowded.ends_with("... use get(project)"), "{crowded}");
}

#[test]
fn short_drops_empty_lines() {
    let panel = Panel {
        project: "alpha".to_string(),
        handoff: Some("done".to_string()),
        ..Panel::default()
    };

    assert_eq!(render(&panel, PanelLevel::Short), "alpha\nHandoff: done");
}

#[test]
fn off_is_empty() {
    assert_eq!(render(&full_panel(), PanelLevel::Off), "");
}

#[test]
fn full_lists_every_section() {
    let panel = Panel {
        overdue: Limited::new((1..=7).map(|n| format!("task {n}")).collect()),
        ..full_panel()
    };

    let text = render(&panel, PanelLevel::Full);

    assert!(text.contains("## Overdue tasks (7)\n- task 1\n"));
    assert!(text.contains("- task 5\n+2 more, use list"));
    assert!(text.contains("## Handoff\n"));
    assert!(text.contains("more detail"));
}

#[tokio::test]
async fn lists_stop_at_five_with_more_count() {
    let Some(fixture) = fixture().await else {
        return;
    };
    for n in 1..=7 {
        fixture
            .task(
                &format!("late {n}"),
                "todo",
                "2026-12-01T00:00:00Z",
                "agent",
            )
            .await;
    }

    let panel = fixture.panel(None).await;

    assert_eq!(panel.overdue.items.len(), 5);
    assert_eq!(panel.overdue.more, 2);
    assert_eq!(panel.overdue.total(), 7);
    assert_eq!(panel.attention, 7);
}

#[tokio::test]
async fn handoff_comes_from_another_session() {
    let Some(fixture) = fixture().await else {
        return;
    };
    fixture.session("claude-a", "handoff from a").await;
    fixture.at(time::Duration::minutes(5));
    fixture
        .session("claude-b", "\n\nhandoff from b\nsecond line")
        .await;
    fixture.at(time::Duration::minutes(10));
    fixture.session("claude-c", "   ").await;

    let from_b = fixture.panel(Some("claude-b")).await;
    let from_c = fixture.panel(Some("claude-c")).await;
    let latest = fixture.panel(None).await;

    assert_eq!(from_b.handoff.as_deref(), Some("handoff from a"));
    assert_eq!(
        from_c.handoff.as_deref(),
        Some("\n\nhandoff from b\nsecond line")
    );
    assert_eq!(latest.handoff, from_c.handoff);
}

#[tokio::test]
async fn plan_progress_counts_checkboxes() {
    let Some(fixture) = fixture().await else {
        return;
    };
    fixture
        .in_project(json!({
            "kind": "document", "title": "dedoduro-mvp", "type": "plan",
            "body": "# Plan\n- [x] one\n- [x] two\n  - [ ] nested\n- [ ] three\nplain - [ ] text\n"
        }))
        .await;
    fixture
        .in_project(json!({
            "kind": "document", "title": "a runbook", "type": "runbook",
            "body": "- [ ] not a plan"
        }))
        .await;

    let panel = fixture.panel(None).await;

    assert_eq!(panel.plans.items.len(), 1);
    assert_eq!(panel.plans.items[0].title, "dedoduro-mvp");
    assert_eq!(panel.plans.items[0].done, 2);
    assert_eq!(panel.plans.items[0].total, 4);
    assert!(render(&panel, PanelLevel::Full).contains("plan dedoduro-mvp: 2 of 4"));
}

#[tokio::test]
async fn overdue_task_counts_only_open_and_active() {
    let Some(fixture) = fixture().await else {
        return;
    };
    let past = "2026-12-01T00:00:00Z";
    fixture.task("todo late", "todo", past, "agent").await;
    fixture.task("doing late", "doing", past, "owner").await;
    fixture.task("done late", "done", past, "agent").await;
    fixture.task("dropped late", "dropped", past, "owner").await;
    fixture
        .task("future", "todo", "2027-01-01T00:00:00Z", "owner")
        .await;
    let before = fixture.panel(None).await;
    fixture.at(time::Duration::days(30));
    let later = fixture.panel(None).await;

    assert_eq!(before.overdue.items, ["todo late", "doing late"]);
    assert_eq!(before.waiting_on_owner.items, ["doing late", "future"]);
    assert_eq!(before.attention, 3);
    assert_eq!(later.overdue.total(), 3);
}

#[tokio::test]
async fn panel_shows_status_relations_pinned_and_counts() {
    let Some(fixture) = fixture().await else {
        return;
    };
    let library = fixture
        .add(json!({"kind": "project", "project": "none", "title": "lib-x", "status": "ongoing"}))
        .await;
    for message in ["first failure", "second failure"] {
        fixture
            .add(json!({
                "kind": "error", "project": library.to_string(),
                "data": {"message": message}
            }))
            .await;
    }
    fixture
        .store
        .link(
            &ctx(),
            LinkChange::Add {
                from: fixture.project,
                to: library,
                kind: "uses".to_string(),
            },
        )
        .await
        .unwrap();
    let note = fixture
        .in_project(json!({"kind": "note", "title": "pinned note", "body": "x"}))
        .await;
    fixture
        .store
        .set(
            &ctx(),
            note,
            vec![dedoduro_core::store::SetChange::Pin(true)],
        )
        .await
        .unwrap();
    fixture
        .in_project(json!({"kind": "error", "data": {"message": "own failure"}}))
        .await;

    let panel = fixture.panel(None).await;
    let text = render(&panel, PanelLevel::Full);

    assert_eq!(panel.project, "alpha");
    assert_eq!(panel.status.as_deref(), Some("ongoing"));
    assert_eq!(panel.status_line.as_deref(), Some("v2 deploy in progress"));
    assert_eq!(panel.open_errors.items, ["own failure"]);
    assert!(text.contains("- uses: lib-x (2 known errors)"));
    assert!(text.contains("- note: pinned note"));
    assert!(text.contains("- error: 1 open"));
    assert!(text.contains("- note: 1"));
}

#[tokio::test]
async fn report_lists_period_in_order() {
    let Some(fixture) = fixture().await else {
        return;
    };
    fixture.at(time::Duration::days(-3));
    fixture.session("claude-old", "before the period").await;
    fixture.at(time::Duration::hours(1));
    fixture.session("claude-a", "first handoff").await;
    fixture.at(time::Duration::hours(2));
    let error = fixture
        .in_project(json!({"kind": "error", "data": {"message": "disk full"}}))
        .await;
    fixture.at(time::Duration::hours(3));
    let task = fixture
        .task("ship it", "doing", "2027-01-01T00:00:00Z", "agent")
        .await;
    fixture.at(time::Duration::hours(4));
    fixture
        .in_project(
            json!({"kind": "document", "title": "use postgres", "type": "decision", "body": "why"}),
        )
        .await;
    fixture.at(time::Duration::hours(5));
    let solution = fixture
        .add(json!({
            "kind": "solution", "project": fixture.project.to_string(),
            "title": "free space", "status": "works"
        }))
        .await;
    fixture
        .store
        .link(
            &ctx(),
            LinkChange::Add {
                from: solution,
                to: error,
                kind: "solves".to_string(),
            },
        )
        .await
        .unwrap();
    fixture.edit(task, json!({"status": "done"})).await;
    fixture.at(time::Duration::hours(6));
    fixture.session("claude-b", "second handoff").await;
    fixture.at(time::Duration::days(3));
    fixture.session("claude-late", "after the period").await;

    let report = fixture
        .store
        .report(fixture.project, BASE, BASE + time::Duration::days(1), None)
        .await
        .unwrap();
    let markdown = dedoduro_core::report::render_markdown(&report);

    let sessions: Vec<_> = report.sessions.iter().map(|s| s.handoff.as_str()).collect();
    assert_eq!(sessions, ["first handoff", "second handoff"]);
    assert_eq!(report.errors_opened.len(), 1);
    assert_eq!(report.errors_opened[0].title, "disk full");
    assert_eq!(report.errors_solved.len(), 1);
    assert_eq!(report.errors_solved[0].id, error);
    assert_eq!(report.decisions.len(), 1);
    assert_eq!(report.decisions[0].title, "use postgres");
    assert_eq!(report.tasks_done.len(), 1);
    assert_eq!(report.tasks_done[0].id, task);
    assert!(markdown.starts_with("# Report: alpha\n"));
    let first = markdown.find("first handoff").unwrap();
    let second = markdown.find("second handoff").unwrap();
    assert!(first < second);
    assert!(!markdown.contains("before the period"));
    assert!(!markdown.contains("after the period"));
}

#[tokio::test]
async fn report_filter_keeps_tagged_and_referenced_records() {
    let Some(fixture) = fixture().await else {
        return;
    };
    fixture
        .in_project(json!({
            "kind": "error", "data": {"message": "tagged failure"},
            "tags": ["milestone:v1"]
        }))
        .await;
    fixture
        .in_project(json!({
            "kind": "error", "data": {"message": "referenced failure"},
            "refs": [{"kind": "commit", "value": "a1b2c3"}]
        }))
        .await;
    fixture
        .in_project(json!({"kind": "error", "data": {"message": "plain failure"}}))
        .await;
    let window = (BASE, BASE + time::Duration::days(1));

    let tagged = ReportFilter {
        tag: Some("milestone:v1".parse().unwrap()),
        reference: None,
    };
    let referenced = ReportFilter {
        tag: None,
        reference: Some(Reference {
            kind: "commit".to_string(),
            value: "a1b2c3".to_string(),
            extra: None,
        }),
    };
    let by_tag = fixture
        .store
        .report(fixture.project, window.0, window.1, Some(tagged))
        .await
        .unwrap();
    let by_ref = fixture
        .store
        .report(fixture.project, window.0, window.1, Some(referenced))
        .await
        .unwrap();

    assert_eq!(by_tag.errors_opened.len(), 1);
    assert_eq!(by_tag.errors_opened[0].title, "tagged failure");
    assert_eq!(by_ref.errors_opened.len(), 1);
    assert_eq!(by_ref.errors_opened[0].title, "referenced failure");
}

#[test]
fn minimal_cuts_the_handoff_line_at_160_chars() {
    let panel = Panel {
        project: "alpha".to_string(),
        handoff: Some("ã".repeat(300)),
        ..Panel::default()
    };

    let line = render(&panel, PanelLevel::Minimal);

    let expected = format!(
        "alpha: {}... | 0 items need attention, use get(project)",
        "ã".repeat(157)
    );
    assert_eq!(line, expected);
}

#[test]
fn minimal_without_handoff_says_so() {
    let panel = Panel {
        project: "alpha".to_string(),
        attention: 2,
        ..Panel::default()
    };

    assert_eq!(
        render(&panel, PanelLevel::Minimal),
        "alpha: no handoff | 2 items need attention, use get(project)"
    );
}

fn session(title: Option<&str>, handoff: &str) -> ReportSession {
    ReportSession {
        id: RecordId::new(),
        title: title.map(str::to_string),
        at: BASE,
        handoff: handoff.to_string(),
    }
}

fn empty_report() -> Report {
    Report {
        project: "alpha".to_string(),
        since: BASE,
        until: BASE + time::Duration::days(1),
        sessions: Vec::new(),
        errors_opened: Vec::new(),
        errors_solved: Vec::new(),
        decisions: Vec::new(),
        tasks_done: Vec::new(),
        reminders_done: Vec::new(),
        test_runs: Vec::new(),
        hook_runs: Vec::new(),
    }
}

#[test]
fn session_lines_take_a_title_or_the_first_handoff_line_and_keep_indentation() {
    let report = Report {
        sessions: vec![
            session(
                None,
                "\n  migrated the schema \nnext: tests\n  - cover folders",
            ),
            session(Some("named"), "body"),
            session(Some(""), "steps\n  1. run the suite"),
            session(None, "  "),
        ],
        ..empty_report()
    };

    let markdown = render_markdown(&report);

    assert!(
        markdown.contains(
            "- 2026-12-15 10:00: migrated the schema\n    migrated the schema\n  next: tests\n    - cover folders\n"
        ),
        "{markdown}"
    );
    assert!(
        markdown.contains("- 2026-12-15 10:00: named\n  body\n"),
        "{markdown}"
    );
    assert!(
        markdown.contains("- 2026-12-15 10:00: steps\n  steps\n    1. run the suite\n"),
        "{markdown}"
    );
    assert!(markdown.ends_with("- 2026-12-15 10:00\n"), "{markdown}");
}

#[test]
fn empty_report_says_nothing_was_recorded() {
    assert!(render_markdown(&empty_report()).ends_with("\nNothing recorded in this period.\n"));
    let report = Report {
        sessions: vec![session(None, "")],
        ..empty_report()
    };
    assert!(!render_markdown(&report).contains("Nothing recorded"));
}
