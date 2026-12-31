mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dedoduro_core::clock::Clock;
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::{RecordId, TokenId};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{Author, CallContext, NewRecord, ProjectArg, Reference, VersionPatch};
use dedoduro_core::panel::{PanelLevel, render};
use dedoduro_core::report::render_markdown;
use dedoduro_core::search::SearchQuery;
use dedoduro_core::store::{LinkChange, SetChange, Store, StoreConfig};
use dedoduro_core::test_runs::{self, Counts, Flaky, RunResult};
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
    fn now(&self) -> OffsetDateTime {
        BASE + time::Duration::seconds(self.seconds.load(Ordering::SeqCst))
    }

    fn tick(&self, seconds: i64) {
        self.seconds.fetch_add(seconds, Ordering::SeqCst);
    }

    async fn run(&self, data: Value) -> RecordId {
        self.run_with(data, json!({})).await
    }

    async fn run_with(&self, data: Value, extra: Value) -> RecordId {
        let mut value = json!({
            "kind": "test_run", "project": self.project.to_string(), "title": "nextest", "data": data
        });
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let record: NewRecord = serde_json::from_value(value).unwrap();
        self.store.add(&ctx(), record).await.unwrap().id
    }

    async fn hook_run(&self, title: &str, failing: &[&str]) -> RecordId {
        self.tick(60);
        let cases: Vec<Value> = failing
            .iter()
            .map(|name| json!({"name": name, "result": "failed"}))
            .collect();
        self.run_with(
            json!({"mode": "automated", "command": "cargo test", "recorded_by": "hook", "cases": cases}),
            json!({"title": title, "status": "finished"}),
        )
        .await
    }

    async fn document(&self, title: &str) -> RecordId {
        let record: NewRecord = serde_json::from_value(json!({
            "kind": "document", "project": self.project.to_string(), "title": title
        }))
        .unwrap();
        self.store.add(&ctx(), record).await.unwrap().id
    }

    async fn edit(&self, id: RecordId, patch: Value) {
        let view = self.store.get(id).await.unwrap();
        let patch: VersionPatch = serde_json::from_value(patch).unwrap();
        self.store
            .edit(&ctx(), id, view.version.id, patch)
            .await
            .unwrap();
    }

    async fn data(&self, id: RecordId) -> Value {
        self.store.get(id).await.unwrap().version.data
    }

    async fn found(&self, text: &str) -> Vec<RecordId> {
        let hits = self
            .store
            .search(
                &ctx(),
                SearchQuery {
                    query: text.to_string(),
                    ..SearchQuery::default()
                },
            )
            .await
            .unwrap();
        hits.into_iter().map(|hit| hit.id).collect()
    }

    async fn finished_run(&self, command: &str, failing: &[&str], passing: &[&str]) -> RecordId {
        self.tick(60);
        let mut cases: Vec<Value> = failing
            .iter()
            .map(|name| json!({"name": name, "result": "failed"}))
            .collect();
        cases.extend(
            passing
                .iter()
                .map(|name| json!({"name": name, "result": "passed"})),
        );
        self.run_with(
            json!({"mode": "manual", "command": command, "cases": cases}),
            json!({"status": "finished"}),
        )
        .await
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
        "kind": "project", "project": "none", "title": "alpha", "status": "ongoing"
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

#[tokio::test]
async fn manual_run_keeps_every_case_and_computes_counts() {
    let Some(fx) = fixture().await else { return };

    let id = fx
        .run(json!({
            "mode": "manual",
            "counts": {"passed": 99},
            "cases": [
                {"name": "login", "result": "passed"},
                {"name": "logout", "result": "failed", "message": "500"},
                {"name": "export", "result": "skipped"},
                {"name": "import", "result": "passed"}
            ]
        }))
        .await;

    let data = fx.data(id).await;
    assert_eq!(data["cases"].as_array().unwrap().len(), 4);
    assert_eq!(
        data["counts"],
        json!({"passed": 2, "failed": 1, "skipped": 1})
    );
}

#[tokio::test]
async fn automated_run_keeps_only_failed_cases() {
    let Some(fx) = fixture().await else { return };

    let id = fx
        .run(json!({
            "mode": "automated",
            "counts": {"passed": 2, "failed": 1},
            "cases": [
                {"name": "a", "result": "passed"},
                {"name": "b", "result": "failed"},
                {"name": "c", "result": "passed"}
            ]
        }))
        .await;

    let data = fx.data(id).await;
    assert_eq!(data["cases"].as_array().unwrap().len(), 1);
    assert_eq!(data["cases"][0]["name"], "b");
    assert_eq!(
        data["counts"],
        json!({"passed": 2, "failed": 1, "skipped": 0})
    );
}

#[tokio::test]
async fn automated_counts_come_from_cases_when_missing() {
    let Some(fx) = fixture().await else { return };

    let id = fx
        .run(json!({
            "mode": "automated",
            "cases": [
                {"name": "a", "result": "passed"},
                {"name": "b", "result": "failed"},
                {"name": "c", "result": "skipped"},
                {"name": "d", "result": "passed"}
            ]
        }))
        .await;

    let data = fx.data(id).await;
    assert_eq!(
        data["counts"],
        json!({"passed": 2, "failed": 1, "skipped": 1})
    );
    assert_eq!(data["cases"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn finishing_sets_finished_at_and_result() {
    let Some(fx) = fixture().await else { return };
    let passing = fx
        .run(json!({"mode": "automated", "counts": {"passed": 3}}))
        .await;
    let failing = fx
        .run(json!({"mode": "automated", "counts": {"passed": 3, "failed": 1}}))
        .await;
    fx.tick(120);

    fx.edit(passing, json!({"status": "finished"})).await;
    fx.edit(failing, json!({"status": "finished"})).await;

    let passed = fx.data(passing).await;
    assert_eq!(passed["result"], "passed");
    assert_eq!(passed["finished_at"], "2026-12-15T10:02:00Z");
    assert_eq!(fx.data(failing).await["result"], "failed");
}

#[tokio::test]
async fn aborted_run_has_no_result() {
    let Some(fx) = fixture().await else { return };
    let id = fx
        .run(json!({"mode": "automated", "counts": {"failed": 1}}))
        .await;
    fx.tick(30);

    fx.edit(id, json!({"status": "aborted"})).await;

    let data = fx.data(id).await;
    assert_eq!(data["finished_at"], "2026-12-15T10:00:30Z");
    assert!(data.get("result").is_none());
}

#[tokio::test]
async fn running_run_has_no_result() {
    let Some(fx) = fixture().await else { return };

    let id = fx.run(json!({"mode": "manual"})).await;

    let data = fx.data(id).await;
    assert!(data.get("result").is_none());
    assert!(data.get("finished_at").is_none());
    assert_eq!(data["started_at"], "2026-12-15T10:00:00Z");
    assert_eq!(
        fx.store.get(id).await.unwrap().version.status.as_deref(),
        Some("running")
    );
}

#[tokio::test]
async fn case_reference_finds_the_run() {
    let Some(fx) = fixture().await else { return };
    let uuid = "7b1f0a52-3c0e-4a0e-9d0a-5c1a2f6f9b11";

    let id = fx
        .run(json!({
            "mode": "manual",
            "cases": [{
                "name": "proposal opens",
                "result": "failed",
                "refs": [{"kind": "transferegov-uuid", "value": uuid}]
            }]
        }))
        .await;

    assert_eq!(fx.found(uuid).await, vec![id]);
}

#[tokio::test]
async fn edit_rewrites_case_references() {
    let Some(fx) = fixture().await else { return };
    let old = "11111111-1111-4111-8111-111111111111";
    let new = "22222222-2222-4222-8222-222222222222";
    let id = fx
        .run(json!({
            "mode": "manual",
            "cases": [{"name": "a", "result": "failed",
                "refs": [{"kind": "transferegov-uuid", "value": old}]}]
        }))
        .await;
    fx.store
        .set(
            &ctx(),
            id,
            vec![SetChange::Refs {
                add: vec![Reference {
                    kind: "sei".to_string(),
                    value: "SEI-0001".to_string(),
                    extra: None,
                }],
                remove: Vec::new(),
            }],
        )
        .await
        .unwrap();

    fx.edit(
        id,
        json!({"data": {
            "mode": "manual",
            "cases": [{"name": "a", "result": "failed",
                "refs": [{"kind": "transferegov-uuid", "value": new}]}]
        }}),
    )
    .await;

    assert!(fx.found(old).await.is_empty());
    assert_eq!(fx.found(new).await, vec![id]);
    assert_eq!(fx.found("SEI-0001").await, vec![id]);
}

#[tokio::test]
async fn flaky_needs_mixed_results_in_last_ten() {
    let Some(fx) = fixture().await else { return };
    fx.finished_run("cargo test", &["always_red", "sometimes"], &["steady"])
        .await;
    fx.finished_run("cargo test", &["always_red"], &["sometimes", "steady"])
        .await;
    fx.finished_run("cargo test", &["always_red", "sometimes"], &["steady"])
        .await;
    fx.tick(60);

    let flaky = test_runs::flaky(fx._db.connection(), fx.project, fx.now())
        .await
        .unwrap();

    assert_eq!(
        flaky,
        vec![Flaky {
            case: "sometimes".to_string(),
            failed: 2,
            runs: 3
        }]
    );
}

#[tokio::test]
async fn flaky_ignores_runs_older_than_the_last_ten() {
    let Some(fx) = fixture().await else { return };
    fx.finished_run("cargo test", &["early"], &[]).await;
    for _ in 0..10 {
        fx.finished_run("cargo test", &[], &["early"]).await;
    }

    let flaky = test_runs::flaky(fx._db.connection(), fx.project, fx.now())
        .await
        .unwrap();

    assert!(flaky.is_empty());
}

#[tokio::test]
async fn flaky_groups_by_procedure_then_command() {
    let Some(fx) = fixture().await else { return };
    let procedure = fx.document("login procedure").await;
    for (failing, passing) in [(&["x"][..], &[][..]), (&[][..], &["x"][..])] {
        let id = fx.finished_run("manual-a", failing, passing).await;
        fx.store
            .link(
                &ctx(),
                LinkChange::Add {
                    from: id,
                    to: procedure,
                    kind: "executes".to_string(),
                },
            )
            .await
            .unwrap();
    }
    fx.finished_run("manual-b", &["x"], &[]).await;
    fx.finished_run("manual-c", &[], &["x"]).await;

    let flaky = test_runs::flaky(fx._db.connection(), fx.project, fx.now())
        .await
        .unwrap();

    assert_eq!(
        flaky,
        vec![Flaky {
            case: "x".to_string(),
            failed: 1,
            runs: 2
        }]
    );
}

#[tokio::test]
async fn panel_shows_latest_run_and_flaky() {
    let Some(fx) = fixture().await else { return };
    fx.finished_run("cargo test", &["sometimes"], &["steady"])
        .await;
    fx.finished_run("cargo test", &[], &["sometimes", "steady"])
        .await;
    let last = fx
        .finished_run("cargo test", &["boom", "sometimes"], &["steady", "ok"])
        .await;

    let panel = fx.store.panel(fx.project, None).await.unwrap();

    let latest = panel.latest_run.clone().unwrap();
    assert_eq!(latest.id, last);
    assert_eq!(latest.result, Some(RunResult::Failed));
    assert_eq!(
        latest.counts,
        Counts {
            passed: 2,
            failed: 2,
            skipped: 0
        }
    );
    assert_eq!(
        panel.flaky.items,
        vec![
            "sometimes failed in 2 of the last 3 runs".to_string(),
            "boom failed in 1 of the last 3 runs".to_string()
        ]
    );
    assert_eq!(panel.attention, 1);
    let short = render(&panel, PanelLevel::Short);
    assert!(
        short.contains("Last test run: failed (2 failed, 2 passed) at 2026-12-15 10:03, nextest"),
        "{short}"
    );
    let full = render(&panel, PanelLevel::Full);
    assert!(full.contains("## Flaky tests (2)\n- sometimes failed in 2 of the last 3 runs\n- boom failed in 1 of the last 3 runs\n"));
    assert!(full.contains("## Test runs\n- nextest: failed (2 failed, 2 passed)\n"));
}

#[tokio::test]
async fn panel_survives_a_run_with_a_far_offset() {
    let Some(fx) = fixture().await else { return };
    let run = fx
        .run_with(
            json!({"mode": "manual", "command": "cargo test", "started_at": "2026-12-14T10:00:00-23:59"}),
            json!({"status": "finished"}),
        )
        .await;

    let panel = fx.store.panel(fx.project, None).await.unwrap();
    let flaky = test_runs::flaky(fx._db.connection(), fx.project, fx.now())
        .await
        .unwrap();
    let report = fx
        .store
        .report(
            fx.project,
            datetime!(2026-12-15 0:00 UTC),
            datetime!(2026-12-16 0:00 UTC),
            None,
        )
        .await
        .unwrap();

    let latest = panel.latest_run.unwrap();
    assert_eq!(latest.id, run);
    assert_eq!(latest.started_at, datetime!(2026-12-15 09:59 UTC));
    assert!(flaky.is_empty());
    assert_eq!(report.test_runs.len(), 1);
}

#[tokio::test]
async fn report_lists_runs_of_period() {
    let Some(fx) = fixture().await else { return };
    fx.finished_run("cargo test", &["a"], &["b"]).await;
    fx.tick(3600 * 24 * 3);
    fx.finished_run("cargo test", &[], &["a", "b"]).await;

    let report = fx
        .store
        .report(
            fx.project,
            datetime!(2026-12-18 0:00 UTC),
            datetime!(2026-12-19 0:00 UTC),
            None,
        )
        .await
        .unwrap();

    assert_eq!(report.test_runs.len(), 1);
    assert_eq!(report.test_runs[0].result, Some(RunResult::Passed));
    let text = render_markdown(&report);
    assert!(
        text.contains("\n## Test runs\n- 2026-12-18 10:02: nextest: passed (2 passed)\n"),
        "{text}"
    );
}

#[tokio::test]
async fn hook_runs_do_not_count_as_flaky() {
    let Some(fx) = fixture().await else { return };
    fx.hook_run("cargo test", &["sometimes"]).await;
    fx.hook_run("cargo test", &[]).await;
    fx.hook_run("cargo test", &[]).await;

    let marked = test_runs::flaky(fx._db.connection(), fx.project, fx.now())
        .await
        .unwrap();
    fx.finished_run("make test", &["sometimes"], &[]).await;
    fx.finished_run("make test", &[], &["sometimes"]).await;
    fx.finished_run("make test", &[], &["sometimes"]).await;
    let unmarked = test_runs::flaky(fx._db.connection(), fx.project, fx.now())
        .await
        .unwrap();

    assert!(marked.is_empty(), "{marked:?}");
    assert_eq!(
        unmarked,
        vec![Flaky {
            case: "sometimes".to_string(),
            failed: 1,
            runs: 3
        }]
    );
}

#[tokio::test]
async fn failed_hook_run_is_shown_but_needs_no_attention() {
    let Some(fx) = fixture().await else { return };

    fx.hook_run("cargo test on local", &["boom"]).await;
    let hooked = fx.store.panel(fx.project, None).await.unwrap();
    fx.finished_run("cargo test", &["boom"], &[]).await;
    let imported = fx.store.panel(fx.project, None).await.unwrap();

    assert_eq!(hooked.attention, 0);
    let latest = hooked.latest_run.unwrap();
    assert_eq!(latest.title, "cargo test on local");
    assert_eq!(latest.result, Some(RunResult::Failed));
    assert_eq!(imported.attention, 1);
}

#[tokio::test]
async fn latest_run_includes_hook_runs() {
    let Some(fx) = fixture().await else { return };
    fx.finished_run("cargo test", &["a"], &[]).await;
    let last = fx.hook_run("cargo test", &[]).await;

    let latest = test_runs::latest(fx._db.connection(), fx.project)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(latest.id, last);
}

#[tokio::test]
async fn recorded_by_accepts_only_hook() {
    let Some(fx) = fixture().await else { return };
    let marked = fx.hook_run("cargo test", &[]).await;
    let record: NewRecord = serde_json::from_value(json!({
        "kind": "test_run", "project": fx.project.to_string(), "title": "nextest",
        "data": {"mode": "automated", "recorded_by": "agent"}
    }))
    .unwrap();

    let refused = fx.store.add(&ctx(), record).await;

    assert_eq!(fx.data(marked).await["recorded_by"], "hook");
    assert!(
        matches!(refused, Err(CoreError::InvalidData(_))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn report_sums_up_hook_runs_by_title() {
    let Some(fx) = fixture().await else { return };
    fx.hook_run("cargo test", &[]).await;
    fx.hook_run("cargo test", &[]).await;
    fx.hook_run("cargo test", &["a"]).await;
    fx.hook_run("pytest", &[]).await;
    fx.finished_run("make test", &[], &["a"]).await;

    let report = fx
        .store
        .report(fx.project, BASE, BASE + time::Duration::days(1), None)
        .await
        .unwrap();
    let text = render_markdown(&report);

    assert!(
        text.ends_with(
            "\n## Test runs\n\
             - 2026-12-15 10:05: nextest: passed (1 passed)\n\
             - cargo test: 3 runs, 1 failed, last failed (1 failed)\n\
             - 2026-12-15 10:04: pytest: passed\n"
        ),
        "{text}"
    );
}

#[tokio::test]
async fn report_leaves_out_a_zero_failed_count() {
    let Some(fx) = fixture().await else { return };
    fx.hook_run("cargo test", &[]).await;
    fx.hook_run("cargo test", &[]).await;

    let report = fx
        .store
        .report(fx.project, BASE, BASE + time::Duration::days(1), None)
        .await
        .unwrap();
    let text = render_markdown(&report);

    assert!(
        text.ends_with("\n## Test runs\n- cargo test: 2 runs, last passed\n"),
        "{text}"
    );
    assert!(!text.contains("Nothing recorded"), "{text}");
}
