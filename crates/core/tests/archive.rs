mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dedoduro_core::archive::{
    self, ArchivedRecord, Attachment, Group, Leftovers, Month, PushedFile,
};
use dedoduro_core::clock::Clock;
use dedoduro_core::files::UploadRequest;
use dedoduro_core::ids::{RecordId, TokenId, VersionId};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{Author, CallContext, NewRecord, ProjectArg, VersionPatch};
use dedoduro_core::store::{SetChange, Store, StoreConfig};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::{Value, json};
use support::TestDb;
use time::OffsetDateTime;
use time::macros::datetime;

struct Fixture {
    db: TestDb,
    store: Store,
    now: Arc<AtomicI64>,
}

impl Fixture {
    fn at(&self, moment: OffsetDateTime) {
        self.now.store(moment.unix_timestamp(), Ordering::SeqCst);
    }

    async fn add(&self, value: Value) -> (RecordId, VersionId) {
        let input: NewRecord = serde_json::from_value(value).unwrap();
        let written = self.store.add(&ctx(), input).await.unwrap();
        (written.id, written.version)
    }

    async fn edit(&self, id: RecordId, base: VersionId, value: Value) -> VersionId {
        let patch: VersionPatch = serde_json::from_value(value).unwrap();
        self.store
            .edit(&ctx(), id, base, patch)
            .await
            .unwrap()
            .version
    }

    async fn run(&self, sql: String) {
        self.db
            .connection()
            .execute_raw(Statement::from_string(DbBackend::Postgres, sql))
            .await
            .unwrap();
    }
}

async fn setup() -> Option<Fixture> {
    let db = support::database().await?;
    migrate(db.connection()).await.unwrap();
    let now = Arc::new(AtomicI64::new(
        datetime!(2026-12-15 10:00 UTC).unix_timestamp(),
    ));
    let ticks = now.clone();
    let clock: Clock = Arc::new(move || {
        OffsetDateTime::from_unix_timestamp(ticks.fetch_add(1, Ordering::SeqCst)).unwrap()
    });
    let store = Store::new(db.connection().clone(), clock, StoreConfig::default());
    Some(Fixture { db, store, now })
}

fn ctx() -> CallContext {
    CallContext {
        author: author(),
        cwd: None,
        git_remote: None,
        project: ProjectArg::FromContext,
    }
}

fn author() -> Author {
    Author {
        token: "01939a4e-0000-7000-8000-000000000001"
            .parse::<TokenId>()
            .unwrap(),
        label: "laptop".to_string(),
        session: Some("session-1".to_string()),
        agent: Some("claude-code".to_string()),
    }
}

fn group(project: Option<RecordId>, year: i32, month: time::Month) -> Group {
    Group {
        project,
        month: Month { year, month },
    }
}

#[tokio::test]
async fn groups_split_by_project_and_utc_month() {
    let Some(fixture) = setup().await else {
        return;
    };
    fixture.at(datetime!(2026-12-31 23:00 UTC));
    let (project, _) = fixture
        .add(json!({"kind": "project", "title": "alpha"}))
        .await;
    fixture.at(datetime!(2027-01-01 00:30 UTC));
    fixture
        .add(json!({"kind": "note", "project": project.to_string(), "title": "january"}))
        .await;
    fixture.at(datetime!(2026-12-31 23:30 UTC));
    fixture
        .add(json!({"kind": "note", "project": project.to_string(), "title": "december"}))
        .await;

    let groups = archive::groups(fixture.db.connection()).await.unwrap();

    assert_eq!(
        groups,
        vec![
            group(None, 2026, time::Month::December),
            group(Some(project), 2026, time::Month::December),
            group(Some(project), 2027, time::Month::January),
        ]
    );
}

#[tokio::test]
async fn group_holds_every_version_tag_ref_link_and_event() {
    let Some(fixture) = setup().await else {
        return;
    };
    let (other, _) = fixture
        .add(json!({"kind": "task", "project": "none", "title": "other"}))
        .await;
    let (id, first) = fixture
        .add(json!({
            "kind": "task",
            "project": "none",
            "title": "ship it",
            "body": "one",
            "tags": ["milestone:v2", "area:core"],
            "refs": [{"kind": "commit", "value": "abc123", "extra": {"branch": "main"}}],
            "links": [{"kind": "relates_to", "to": other.to_string()}],
        }))
        .await;
    let second = fixture.edit(id, first, json!({"body": "two"})).await;
    let third = fixture.edit(id, second, json!({"status": "doing"})).await;
    fixture
        .store
        .set(&ctx(), id, vec![SetChange::Pin(true), SetChange::Freeze])
        .await
        .unwrap();
    fixture
        .run(format!(
            "UPDATE records SET claude_session = 'claude-1' WHERE id = '{id}'"
        ))
        .await;

    let records = archive::records(
        fixture.db.connection(),
        group(None, 2026, time::Month::December),
    )
    .await
    .unwrap();

    assert_eq!(records.len(), 2);
    let linked = &records[0];
    assert_eq!(linked.id, other);
    assert!(linked.links.is_empty());
    let task = &records[1];
    assert_eq!(task.id, id);
    assert_eq!(task.kind, "task");
    assert_eq!(task.project, None);
    assert_eq!(task.author, author());
    assert!(task.pinned);
    assert!(task.frozen);
    assert_eq!(task.claude_session.as_deref(), Some("claude-1"));
    assert_eq!(task.current_version, third);
    let versions: Vec<_> = task.versions.iter().map(|version| version.id).collect();
    assert_eq!(versions, vec![first, second, third]);
    assert_eq!(task.versions[0].record_id, id);
    assert_eq!(task.versions[0].body, "one");
    assert_eq!(task.versions[1].body, "two");
    assert_eq!(task.versions[2].status.as_deref(), Some("doing"));
    let tags: Vec<_> = task.tags.iter().cloned().map(String::from).collect();
    assert_eq!(tags, ["area:core", "milestone:v2"]);
    assert_eq!(task.refs.len(), 1);
    assert_eq!(task.refs[0].reference.value, "abc123");
    assert_eq!(
        task.refs[0].reference.extra,
        Some(json!({"branch": "main"}))
    );
    assert!(!task.refs[0].from_case);
    assert_eq!(task.links.len(), 1);
    assert_eq!(task.links[0].kind, "relates_to");
    assert_eq!(task.links[0].to, other);
    assert_eq!(task.links[0].author, author());
    assert_eq!(task.links[0].created_at, datetime!(2026-12-15 10:00:01 UTC));
    let actions: Vec<_> = task
        .events
        .iter()
        .map(|event| event.action.as_str())
        .collect();
    assert_eq!(actions, ["pin", "freeze"]);
    let text = serde_json::to_value(task).unwrap();
    assert_eq!(text["created_at"], "2026-12-15T10:00:01Z");
    assert_eq!(
        serde_json::from_value::<ArchivedRecord>(text).unwrap(),
        *task
    );
}

#[tokio::test]
async fn records_of_other_groups_are_left_out() {
    let Some(fixture) = setup().await else {
        return;
    };
    let (project, _) = fixture
        .add(json!({"kind": "project", "title": "alpha"}))
        .await;
    let (wanted, _) = fixture
        .add(json!({"kind": "note", "project": project.to_string(), "title": "wanted"}))
        .await;
    fixture
        .add(json!({"kind": "note", "project": "none", "title": "no project"}))
        .await;
    fixture.at(datetime!(2027-01-01 00:00 UTC));
    fixture
        .add(json!({"kind": "note", "project": project.to_string(), "title": "next month"}))
        .await;

    let records = archive::records(
        fixture.db.connection(),
        group(Some(project), 2026, time::Month::December),
    )
    .await
    .unwrap();

    let ids: Vec<_> = records.iter().map(|record| record.id).collect();
    assert_eq!(ids, vec![wanted]);
    assert_eq!(records[0].versions.len(), 1);
}

async fn upload(fixture: &Fixture, request: UploadRequest, size: u64) -> (RecordId, VersionId) {
    let ticket = fixture
        .store
        .request_upload(&ctx(), request, 1000)
        .await
        .unwrap();
    let claim = fixture
        .store
        .start_upload(ticket.id, ticket.token.expose())
        .await
        .unwrap();
    let written = fixture
        .store
        .finish_upload(claim, size, "0a".to_owned(), 1000, Vec::new())
        .await
        .unwrap();
    (written.id, written.version)
}

#[tokio::test]
async fn attachments_list_every_version_with_its_size() {
    let Some(fixture) = setup().await else {
        return;
    };
    let new = UploadRequest::New {
        project: ProjectArg::None,
        path: None,
        name: "report.txt".to_string(),
        mime: "text/plain".to_string(),
        attach_to: None,
    };
    let (id, first) = upload(&fixture, new, 100).await;
    let again = UploadRequest::Version {
        record: id,
        mime: None,
    };
    let (_, second) = upload(&fixture, again, 250).await;
    let renamed = fixture
        .edit(id, second, json!({"name": "summary.txt"}))
        .await;
    assert_ne!(renamed, second);
    fixture
        .add(json!({"kind": "note", "project": "none", "title": "not a file"}))
        .await;

    let attachments = archive::attachments(fixture.db.connection()).await.unwrap();

    assert_eq!(
        attachments,
        vec![
            Attachment {
                record: id,
                version: first,
                bytes: 100
            },
            Attachment {
                record: id,
                version: second,
                bytes: 250
            },
        ]
    );
}

#[tokio::test]
async fn tag_key_with_a_colon_survives_the_archived_text() {
    let Some(fixture) = setup().await else {
        return;
    };
    let (id, _) = fixture
        .add(json!({"kind": "note", "project": "none", "title": "tagged"}))
        .await;
    fixture
        .run(format!(
            "INSERT INTO record_tags (record_id, key, value) VALUES ('{id}', '[REDACTED:rule]', 'x')"
        ))
        .await;
    let records = archive::records(
        fixture.db.connection(),
        group(None, 2026, time::Month::December),
    )
    .await
    .unwrap();

    let text = serde_json::to_string(&records[0]).unwrap();
    let read: ArchivedRecord = serde_json::from_str(&text).unwrap();

    assert_eq!(read, records[0]);
    assert_eq!(read.tags[0].key, "[REDACTED:rule]");
}

#[tokio::test]
async fn equal_timestamps_are_ordered_by_id() {
    let Some(fixture) = setup().await else {
        return;
    };
    let (target, _) = fixture
        .add(json!({"kind": "note", "project": "none", "title": "target"}))
        .await;
    let (id, first) = fixture
        .add(json!({"kind": "note", "project": "none", "title": "source"}))
        .await;
    let author = serde_json::to_string(&author()).unwrap();
    let at = "2026-12-20T00:00:00Z";
    let [low, high] = [
        "ffffffff-0000-7000-8000-000000000001",
        "ffffffff-0000-7000-8000-000000000002",
    ];
    for (row, kind, action) in [(high, "uses", "second"), (low, "relates_to", "first")] {
        fixture
            .run(format!(
                "INSERT INTO record_versions (id, record_id, created_at, author, body, data) VALUES ('{row}', '{id}', '{at}', '{author}', '{action}', '{{}}')"
            ))
            .await;
        fixture
            .run(format!(
                "INSERT INTO links (id, from_id, to_id, kind, author, created_at) VALUES ('{row}', '{id}', '{target}', '{kind}', '{author}', '{at}')"
            ))
            .await;
        fixture
            .run(format!(
                "INSERT INTO events (id, record_id, at, author, action) VALUES ('{row}', '{id}', '{at}', '{author}', '{action}')"
            ))
            .await;
    }

    let records = archive::records(
        fixture.db.connection(),
        group(None, 2026, time::Month::December),
    )
    .await
    .unwrap();

    let source = &records[1];
    let versions: Vec<_> = source.versions.iter().map(|version| version.id).collect();
    assert_eq!(
        versions,
        vec![first, low.parse().unwrap(), high.parse().unwrap()]
    );
    let links: Vec<_> = source.links.iter().map(|link| link.kind.as_str()).collect();
    assert_eq!(links, ["relates_to", "uses"]);
    let events: Vec<_> = source
        .events
        .iter()
        .map(|event| event.action.as_str())
        .collect();
    assert_eq!(events, ["first", "second"]);
}

fn file(path: &str, version: u8) -> PushedFile {
    PushedFile {
        path: path.to_string(),
        subject: format!("subject of {path}"),
        content_hash: vec![version],
        blob: format!("blob {version}"),
    }
}

#[tokio::test]
async fn save_push_records_and_forgets_files() {
    let Some(fixture) = setup().await else {
        return;
    };
    let db = fixture.db.connection();
    let saved = [file("records/a", 1), file("files/b", 2)];
    archive::save_push(
        db,
        Some("first"),
        &saved,
        &[],
        datetime!(2026-12-15 10:00 UTC),
    )
    .await
    .unwrap();

    archive::save_push(
        db,
        Some("second"),
        &[file("records/a", 3)],
        &["files/b".to_string()],
        datetime!(2026-12-16 10:00 UTC),
    )
    .await
    .unwrap();

    let pushed = archive::pushed_files(db).await.unwrap();
    assert_eq!(
        pushed.into_iter().collect::<Vec<_>>(),
        vec![("records/a".to_string(), file("records/a", 3))]
    );
    let state = archive::state(db).await.unwrap().unwrap();
    assert_eq!(state.last_commit.as_deref(), Some("second"));
    assert_eq!(state.watched_since, datetime!(2026-12-15 10:00 UTC));
}

#[tokio::test]
async fn save_push_without_a_commit_keeps_the_last_one() {
    let Some(fixture) = setup().await else {
        return;
    };
    let db = fixture.db.connection();
    let saved = [file("records/a", 1)];
    archive::save_push(
        db,
        Some("first"),
        &saved,
        &[],
        datetime!(2026-12-15 10:00 UTC),
    )
    .await
    .unwrap();

    archive::save_push(
        db,
        None,
        &[],
        &["records/a".to_string()],
        datetime!(2026-12-16 10:00 UTC),
    )
    .await
    .unwrap();

    assert!(archive::pushed_files(db).await.unwrap().is_empty());
    let state = archive::state(db).await.unwrap().unwrap();
    assert_eq!(state.last_commit.as_deref(), Some("first"));
}

#[tokio::test]
async fn failure_streak_keeps_its_first_moment_and_success_clears_it() {
    let Some(fixture) = setup().await else {
        return;
    };
    let db = fixture.db.connection();
    assert_eq!(archive::state(db).await.unwrap(), None);
    archive::watch(db, datetime!(2026-12-15 10:00 UTC))
        .await
        .unwrap();
    archive::watch(db, datetime!(2026-12-15 11:00 UTC))
        .await
        .unwrap();

    archive::failed(db, "offline", datetime!(2026-12-16 10:00 UTC))
        .await
        .unwrap();
    archive::failed(db, "refused", datetime!(2026-12-17 10:00 UTC))
        .await
        .unwrap();

    let failing = archive::state(db).await.unwrap().unwrap();
    assert_eq!(failing.watched_since, datetime!(2026-12-15 10:00 UTC));
    assert_eq!(failing.failed_at, Some(datetime!(2026-12-16 10:00 UTC)));
    assert_eq!(failing.last_error.as_deref(), Some("refused"));
    assert_eq!(failing.succeeded_at, None);

    let left = Leftovers {
        skipped_attachments: 2,
        unknown_files: 3,
    };
    archive::succeeded(db, left, datetime!(2026-12-18 10:00 UTC))
        .await
        .unwrap();

    let recovered = archive::state(db).await.unwrap().unwrap();
    assert_eq!(
        recovered.succeeded_at,
        Some(datetime!(2026-12-18 10:00 UTC))
    );
    assert_eq!(recovered.failed_at, None);
    assert_eq!(recovered.last_error, None);
    assert_eq!(recovered.leftovers, left);

    archive::failed(db, "offline", datetime!(2026-12-19 10:00 UTC))
        .await
        .unwrap();
    assert_eq!(archive::state(db).await.unwrap().unwrap().leftovers, left);
    archive::succeeded(db, Leftovers::default(), datetime!(2026-12-20 10:00 UTC))
        .await
        .unwrap();
    assert_eq!(
        archive::state(db).await.unwrap().unwrap().leftovers,
        Leftovers::default()
    );
}
