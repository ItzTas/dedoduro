mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dedoduro_core::clock::Clock;
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::{RecordId, TokenId};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{Author, CallContext, NewRecord, ProjectArg, VersionPatch};
use dedoduro_core::panel::{PanelLevel, render};
use dedoduro_core::pending::{Action, Approver};
use dedoduro_core::reminders::{self, Channel};
use dedoduro_core::report::render_markdown;
use dedoduro_core::schedule::TimeZone;
use dedoduro_core::store::{HistoryEntry, Store, StoreConfig, Written};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::{Value, json};
use support::TestDb;
use time::OffsetDateTime;
use time::macros::datetime;

const BASE: OffsetDateTime = datetime!(2026-12-15 10:00 UTC);

struct Fixture {
    db: TestDb,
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

    async fn try_add(&self, title: &str, data: Value) -> Result<Written, CoreError> {
        let record: NewRecord = serde_json::from_value(json!({
            "kind": "reminder", "project": self.project.to_string(), "title": title, "data": data
        }))
        .unwrap();
        self.store.add(&ctx(), record).await
    }

    async fn add(&self, title: &str, data: Value) -> RecordId {
        self.try_add(title, data).await.unwrap().id
    }

    async fn try_edit(&self, id: RecordId, patch: Value) -> Result<Written, CoreError> {
        let view = self.store.get(id).await.unwrap();
        let patch: VersionPatch = serde_json::from_value(patch).unwrap();
        self.store.edit(&ctx(), id, view.version.id, patch).await
    }

    async fn edit(&self, id: RecordId, patch: Value) -> Written {
        self.try_edit(id, patch).await.unwrap()
    }

    async fn data(&self, id: RecordId) -> Value {
        self.store.get(id).await.unwrap().version.data
    }

    async fn status(&self, id: RecordId) -> String {
        self.store.get(id).await.unwrap().version.status.unwrap()
    }

    async fn due(&self, project: Option<RecordId>) -> Vec<String> {
        reminders::due(self.db.connection(), project, self.now())
            .await
            .unwrap()
            .into_iter()
            .map(|reminder| reminder.title)
            .collect()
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

async fn fixture_in(zone: &str) -> Option<Fixture> {
    let db = support::database().await?;
    migrate(db.connection()).await.unwrap();
    let seconds = Arc::new(AtomicI64::new(0));
    let clock: Clock = {
        let seconds = Arc::clone(&seconds);
        Arc::new(move || BASE + time::Duration::seconds(seconds.load(Ordering::SeqCst)))
    };
    let config = StoreConfig {
        time_zone: TimeZone::get(zone).unwrap(),
    };
    let store = Store::new(db.connection().clone(), clock, config);
    let project: NewRecord = serde_json::from_value(json!({
        "kind": "project", "project": "none", "title": "alpha", "status": "ongoing"
    }))
    .unwrap();
    let project = store.add(&ctx(), project).await.unwrap().id;
    Some(Fixture {
        db,
        store,
        seconds,
        project,
    })
}

async fn fixture() -> Option<Fixture> {
    fixture_in("UTC").await
}

#[tokio::test]
async fn reminder_requires_at() {
    let Some(fx) = fixture().await else { return };

    let refused = fx.try_add("check CI", json!({})).await.unwrap_err();

    let CoreError::InvalidData(invalid) = refused else {
        panic!("expected invalid data, got {refused:?}");
    };
    assert_eq!(invalid.kind, "reminder");
    assert!(invalid.errors[0].contains("at"), "{:?}", invalid.errors);
    assert!(invalid.fields.contains("repeat"), "{}", invalid.fields);
}

#[tokio::test]
async fn who_defaults_to_owner() {
    let Some(fx) = fixture().await else { return };

    let id = fx
        .add("renew cert", json!({"at": "2027-01-10T09:00:00Z"}))
        .await;

    assert_eq!(fx.data(id).await["who"], "owner");
    assert_eq!(fx.status(id).await, "waiting");
}

#[tokio::test]
async fn at_is_stored_in_utc_truncated_to_whole_seconds() {
    let Some(fx) = fixture().await else { return };

    let fractional = fx.add("a", json!({"at": "2027-01-10T09:00:00.789Z"})).await;
    let offset = fx
        .add("b", json!({"at": "2027-01-10T06:00:00-03:00"}))
        .await;

    assert_eq!(fx.data(fractional).await["at"], "2027-01-10T09:00:00Z");
    assert_eq!(fx.data(offset).await["at"], "2027-01-10T09:00:00Z");
}

#[tokio::test]
async fn anchor_is_set_by_server_and_refused_from_caller() {
    let Some(fx) = fixture_in("America/Sao_Paulo").await else {
        return;
    };

    let id = fx
        .add(
            "pay rent",
            json!({"at": "2027-02-01T01:00:00Z", "repeat": "monthly"}),
        )
        .await;
    let refused = fx
        .try_add(
            "x",
            json!({"at": "2027-02-01T01:00:00Z", "anchor": "2027-02-01T01:00:00"}),
        )
        .await
        .unwrap_err();

    assert_eq!(fx.data(id).await["anchor"], "2027-01-31T22:00:00");
    let CoreError::InvalidData(invalid) = refused else {
        panic!("expected invalid data, got {refused:?}");
    };
    assert!(invalid.errors[0].contains("anchor"), "{:?}", invalid.errors);
    let edited = fx
        .try_edit(
            id,
            json!({"data": {"at": "2027-02-02T01:00:00Z", "repeat": "monthly", "who": "owner", "anchor": "2027-02-02T01:00:00"}}),
        )
        .await
        .unwrap_err();
    assert!(matches!(edited, CoreError::InvalidData(_)));
}

#[tokio::test]
async fn done_on_repeating_moves_at_and_stays_waiting() {
    let Some(fx) = fixture().await else { return };
    let id = fx
        .add(
            "check the backup",
            json!({"at": "2026-12-10T09:00:00Z", "repeat": "monthly"}),
        )
        .await;

    let written = fx.edit(id, json!({"status": "done"})).await;

    assert_eq!(fx.status(id).await, "waiting");
    let data = fx.data(id).await;
    assert_eq!(data["at"], "2027-01-10T09:00:00Z");
    assert_eq!(data["repeat"], "monthly");
    assert_eq!(written.next.as_deref(), Some("2027-01-10 09:00"));
    let completions: Vec<Value> = fx
        .store
        .history(id)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|entry| match entry {
            HistoryEntry::Event { action, detail, .. } if action == "reminder_completed" => detail,
            _ => None,
        })
        .collect();
    assert_eq!(
        completions,
        vec![json!({"occurrence": "2026-12-10T09:00:00Z"})]
    );
}

#[tokio::test]
async fn snooze_keeps_anchor() {
    let Some(fx) = fixture().await else { return };
    let id = fx
        .add(
            "pay rent",
            json!({"at": "2027-01-31T09:00:00Z", "repeat": "monthly"}),
        )
        .await;

    let written = fx
        .edit(
            id,
            json!({"data": {"at": "2027-02-03T09:00:00Z", "repeat": "monthly"}}),
        )
        .await;

    let data = fx.data(id).await;
    assert_eq!(data["at"], "2027-02-03T09:00:00Z");
    assert_eq!(data["anchor"], "2027-01-31T09:00:00");
    assert_eq!(written.next, None);
    assert_eq!(fx.status(id).await, "waiting");
}

#[tokio::test]
async fn changing_repeat_takes_anchor_from_the_new_at() {
    let Some(fx) = fixture().await else { return };
    let id = fx
        .add("pay rent", json!({"at": "2027-01-31T09:00:00Z"}))
        .await;

    fx.edit(
        id,
        json!({"data": {"at": "2027-02-05T09:00:00Z", "repeat": "monthly"}}),
    )
    .await;

    assert_eq!(fx.data(id).await["anchor"], "2027-02-05T09:00:00");
}

#[tokio::test]
async fn done_on_single_reminder_closes_it() {
    let Some(fx) = fixture().await else { return };
    let id = fx
        .add("renew cert", json!({"at": "2026-12-10T09:00:00Z"}))
        .await;

    let written = fx.edit(id, json!({"status": "done"})).await;

    assert_eq!(fx.status(id).await, "done");
    assert_eq!(fx.data(id).await["at"], "2026-12-10T09:00:00Z");
    assert_eq!(written.next, None);
    let events = fx
        .store
        .history(id)
        .await
        .unwrap()
        .into_iter()
        .filter(|entry| matches!(entry, HistoryEntry::Event { .. }))
        .count();
    assert_eq!(events, 0);
}

#[tokio::test]
async fn due_is_open_and_past() {
    let Some(fx) = fixture().await else { return };
    fx.add("late", json!({"at": "2026-12-15T09:00:00Z"})).await;
    fx.add("exactly now", json!({"at": "2026-12-15T10:00:00Z"}))
        .await;
    fx.add("later", json!({"at": "2026-12-15T10:00:01Z"})).await;
    let finished = fx
        .add("finished", json!({"at": "2026-12-14T09:00:00Z"}))
        .await;
    let dropped = fx
        .add("dropped", json!({"at": "2026-12-14T09:00:00Z"}))
        .await;
    fx.edit(finished, json!({"status": "done"})).await;
    fx.edit(dropped, json!({"status": "dropped"})).await;

    let due = fx.due(None).await;

    assert_eq!(due, vec!["late", "exactly now"]);
    assert_eq!(fx.due(Some(fx.project)).await, due);
    assert_eq!(fx.due(Some(RecordId::new())).await, Vec::<String>::new());
}

#[tokio::test]
async fn schedule_excludes_fully_delivered_occurrences() {
    let Some(fx) = fixture().await else { return };
    let announced = fx
        .add("announced", json!({"at": "2026-12-15T10:05:00Z"}))
        .await;
    let half = fx
        .add("half announced", json!({"at": "2026-12-15T10:10:00Z"}))
        .await;
    fx.add("fresh", json!({"at": "2026-12-15T10:20:00Z"})).await;
    fx.add("beyond", json!({"at": "2026-12-15T12:00:00Z"}))
        .await;
    let db = fx.db.connection();
    let occurrence = datetime!(2026-12-15 10:05 UTC);
    for channel in [Channel::Desktop, Channel::Inbox] {
        reminders::delivered(db, announced, occurrence, channel, fx.now())
            .await
            .unwrap();
    }
    reminders::delivered(
        db,
        half,
        datetime!(2026-12-15 10:10 UTC),
        Channel::Desktop,
        fx.now(),
    )
    .await
    .unwrap();

    let schedule = reminders::schedule(db, fx.now() + time::Duration::hours(1))
        .await
        .unwrap();

    let titles: Vec<&str> = schedule.iter().map(|o| o.title.as_str()).collect();
    assert_eq!(titles, vec!["half announced", "fresh"]);
    assert_eq!(schedule[0].delivered, vec![Channel::Desktop]);
    assert_eq!(schedule[0].reminder, half);
    assert_eq!(schedule[0].occurrence, datetime!(2026-12-15 10:10 UTC));
    assert_eq!(schedule[1].delivered, Vec::<Channel>::new());
    let project = schedule[0].project.as_ref().unwrap();
    assert_eq!((project.id, project.name.as_str()), (fx.project, "alpha"));
}

#[tokio::test]
async fn delivered_is_idempotent() {
    let Some(fx) = fixture().await else { return };
    let id = fx
        .add("check CI", json!({"at": "2026-12-15T10:05:00Z"}))
        .await;
    let db = fx.db.connection();
    let occurrence = datetime!(2026-12-15 10:05 UTC);

    let first = reminders::delivered(db, id, occurrence, Channel::Inbox, fx.now())
        .await
        .unwrap();
    let again = reminders::delivered(db, id, occurrence, Channel::Inbox, fx.now())
        .await
        .unwrap();
    let other_channel = reminders::delivered(db, id, occurrence, Channel::Desktop, fx.now())
        .await
        .unwrap();
    let missing = reminders::delivered(db, RecordId::new(), occurrence, Channel::Inbox, fx.now())
        .await
        .unwrap_err();

    assert!(first);
    assert!(!again);
    assert!(other_channel);
    assert!(matches!(missing, CoreError::NotFound(_)));
}

#[tokio::test]
async fn panel_counts_owner_and_lists_agent_reminders() {
    let Some(fx) = fixture().await else { return };
    fx.add(
        "renew cert",
        json!({"at": "2026-12-15T08:00:00Z", "who": "owner"}),
    )
    .await;
    fx.add(
        "check CI",
        json!({"at": "2026-12-15T09:00:00Z", "who": "agent"}),
    )
    .await;
    fx.add(
        "drop the workaround",
        json!({"at": "2026-12-15T09:30:00Z", "who": "anyone"}),
    )
    .await;
    fx.add(
        "next week",
        json!({"at": "2026-12-22T09:00:00Z", "who": "agent"}),
    )
    .await;

    let panel = fx.store.panel(fx.project, None).await.unwrap();

    assert_eq!(
        panel.due_reminders.for_agents.items,
        vec!["check CI", "drop the workaround"]
    );
    assert_eq!(panel.due_reminders.for_owner, 1);
    assert_eq!(panel.attention, 2);
    let short = render(&panel, PanelLevel::Short);
    assert!(
        short.contains("Due reminders: 3 (2 for you): check CI, drop the workaround"),
        "{short}"
    );
}

#[tokio::test]
async fn report_counts_single_and_repeating_reminders_done() {
    let Some(fx) = fixture().await else { return };
    let single = fx
        .add("renew cert", json!({"at": "2026-12-14T09:00:00Z"}))
        .await;
    let repeating = fx
        .add(
            "check the backup",
            json!({"at": "2026-12-14T09:00:00Z", "repeat": "weekly"}),
        )
        .await;
    let snoozed = fx
        .add(
            "water plants",
            json!({"at": "2026-12-14T09:00:00Z", "repeat": "daily"}),
        )
        .await;
    fx.tick(60);
    fx.edit(single, json!({"status": "done"})).await;
    fx.edit(repeating, json!({"status": "done"})).await;
    fx.edit(
        snoozed,
        json!({"data": {"at": "2026-12-16T09:00:00Z", "repeat": "daily"}}),
    )
    .await;

    let report = fx
        .store
        .report(fx.project, BASE, BASE + time::Duration::days(1), None)
        .await
        .unwrap();

    let titles: Vec<&str> = report
        .reminders_done
        .iter()
        .map(|item| item.title.as_str())
        .collect();
    assert_eq!(titles, vec!["renew cert", "check the backup"]);
    assert!(render_markdown(&report).contains("## Reminders done"));
}

#[tokio::test]
async fn deleting_target_record_deletes_reminder() {
    let Some(fx) = fixture().await else { return };
    let note: NewRecord = serde_json::from_value(json!({
        "kind": "note", "project": fx.project.to_string(), "title": "evidence"
    }))
    .unwrap();
    let note = fx.store.add(&ctx(), note).await.unwrap().id;
    let reminder: NewRecord = serde_json::from_value(json!({
        "kind": "reminder", "project": fx.project.to_string(), "title": "revisit",
        "data": {"at": "2027-01-10T09:00:00Z"},
        "links": [{"kind": "reminds_about", "to": note.to_string()}]
    }))
    .unwrap();
    let reminder = fx.store.add(&ctx(), reminder).await.unwrap().id;
    fx.db
        .connection()
        .execute_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "INSERT INTO tokens (id, label, hash, created_at) VALUES ('{}', 'laptop', '\\x00', now())",
                ctx().author.token
            ),
        ))
        .await
        .unwrap();
    let pending = fx
        .store
        .request(&ctx(), Action::Delete { record: note })
        .await
        .unwrap();

    fx.store
        .approve(pending.id, Approver::Container)
        .await
        .unwrap();

    assert!(matches!(
        fx.store.get(reminder).await,
        Err(CoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn at_out_of_range_is_invalid_data() {
    let Some(fx) = fixture().await else { return };

    for at in ["9999-12-31T23:30:00-01:00", "9999-12-31T00:00:00Z"] {
        let refused = fx.try_add("x", json!({"at": at})).await.unwrap_err();

        let CoreError::InvalidData(invalid) = refused else {
            panic!("expected invalid data for {at}, got {refused:?}");
        };
        assert!(
            invalid.errors[0].contains("at is out of range"),
            "{:?}",
            invalid.errors
        );
    }
}

#[tokio::test]
async fn snooze_with_fetched_data_keeps_repeat_and_who() {
    let Some(fx) = fixture().await else { return };
    let id = fx
        .add(
            "check CI",
            json!({"at": "2027-01-31T09:00:00Z", "repeat": "monthly", "who": "agent"}),
        )
        .await;
    let mut data = fx.data(id).await;
    let anchor = data["anchor"].clone();
    data["at"] = json!("2027-02-03T09:00:00Z");

    fx.edit(id, json!({"data": data})).await;

    let after = fx.data(id).await;
    assert_eq!(after["at"], "2027-02-03T09:00:00Z");
    assert_eq!(after["repeat"], "monthly");
    assert_eq!(after["who"], "agent");
    assert_eq!(after["anchor"], anchor);
}

#[tokio::test]
async fn completing_early_moves_to_the_following_period() {
    let Some(fx) = fixture().await else { return };
    let id = fx
        .add(
            "check the backup",
            json!({"at": "2026-12-20T09:00:00Z", "repeat": "monthly"}),
        )
        .await;

    fx.edit(id, json!({"status": "done"})).await;

    assert_eq!(fx.data(id).await["at"], "2027-01-20T09:00:00Z");
}
