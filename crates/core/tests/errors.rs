mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dedoduro_core::clock::Clock;
use dedoduro_core::error::CoreError;
use dedoduro_core::errors::{
    DUPLICATE_THRESHOLD, find_duplicates, normalize_message, salient_compatible, salient_tokens,
    seen,
};
use dedoduro_core::ids::{RecordId, TokenId};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{Author, CallContext, Category, NewRecord, ProjectArg, VersionPatch};
use dedoduro_core::store::{Definition, LinkChange, SetChange, Store, StoreConfig, Written};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::{Value, json};
use support::TestDb;
use time::macros::datetime;

const PAIRS: &str = include_str!("../testdata/errors/pairs.txt");

fn ticking_clock() -> Clock {
    let ticks = Arc::new(AtomicI64::new(0));
    Arc::new(move || {
        datetime!(2026-12-15 10:00 UTC)
            + time::Duration::seconds(ticks.fetch_add(1, Ordering::SeqCst))
    })
}

async fn setup() -> Option<(TestDb, Store)> {
    let db = support::database().await?;
    migrate(db.connection()).await.unwrap();
    let store = Store::new(
        db.connection().clone(),
        ticking_clock(),
        StoreConfig::default(),
    );
    Some((db, store))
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

fn record(value: Value) -> NewRecord {
    serde_json::from_value(value).unwrap()
}

async fn add(store: &Store, value: Value) -> Written {
    store.add(&ctx(), record(value)).await.unwrap()
}

async fn add_error(store: &Store, message: &str) -> RecordId {
    add(
        store,
        json!({"kind": "error", "project": "none", "data": {"message": message}}),
    )
    .await
    .id
}

async fn add_solution(store: &Store, title: &str, status: &str) -> RecordId {
    add(
        store,
        json!({"kind": "solution", "project": "none", "title": title, "status": status}),
    )
    .await
    .id
}

async fn solve(store: &Store, solution: RecordId, error: RecordId) {
    store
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
}

async fn set_status(store: &Store, id: RecordId, status: &str) {
    let view = store.get(id).await.unwrap();
    let patch: VersionPatch = serde_json::from_value(json!({"status": status})).unwrap();
    store
        .edit(&ctx(), id, view.version.id, patch)
        .await
        .unwrap();
}

async fn status_of(store: &Store, id: RecordId) -> String {
    store.get(id).await.unwrap().version.status.unwrap()
}

async fn similarity(db: &TestDb, left: &str, right: &str) -> f32 {
    db.connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT similarity($1, $2)",
            vec![left.into(), right.into()],
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index::<f32>(0)
        .unwrap()
}

fn duplicate_matches(result: Result<Written, CoreError>) -> Vec<dedoduro_core::model::ErrorMatch> {
    match result.unwrap_err() {
        CoreError::DuplicateError { matches } => matches,
        other => panic!("expected DuplicateError, got {other:?}"),
    }
}

#[tokio::test]
async fn near_duplicate_error_is_refused_with_solutions() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let error = add_error(&store, "linker `cc` not found").await;
    let working = add_solution(&store, "install base-devel", "works").await;
    let failed = add_solution(&store, "clear the cache", "failed").await;
    solve(&store, working, error).await;
    solve(&store, failed, error).await;

    let refused = duplicate_matches(
        store
            .add(
                &ctx(),
                record(json!({"kind": "error", "project": "none", "data": {"message": "linker `cc` not found"}})),
            )
            .await,
    );

    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].id, error);
    assert_eq!(refused[0].status.as_deref(), Some("solved"));
    assert_eq!(refused[0].working_solutions, vec!["install base-devel"]);
}

#[tokio::test]
async fn duplicate_check_spans_projects() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let alpha = add(
        &store,
        json!({"kind": "project", "project": "none", "title": "alpha"}),
    )
    .await;
    let beta = add(
        &store,
        json!({"kind": "project", "project": "none", "title": "beta"}),
    )
    .await;
    let original = add(
        &store,
        json!({"kind": "error", "project": alpha.id.to_string(), "data": {"message": "port 5432 is already allocated"}}),
    )
    .await;

    let refused = duplicate_matches(
        store
            .add(
                &ctx(),
                record(json!({"kind": "error", "project": beta.id.to_string(), "data": {"message": "port 5432 is already allocated"}})),
            )
            .await,
    );

    assert_eq!(refused[0].id, original.id);
    assert_eq!(refused[0].project.as_deref(), Some("alpha"));
}

#[tokio::test]
async fn distinct_true_adds_and_is_stored() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    add_error(&store, "connection reset by peer").await;

    let second = add(
        &store,
        json!({"kind": "error", "project": "none", "data": {"message": "connection reset by peer", "distinct": true}}),
    )
    .await;

    let view = store.get(second.id).await.unwrap();
    assert_eq!(view.version.data["distinct"], json!(true));
}

#[tokio::test]
async fn same_error_with_other_path_and_line_is_a_duplicate() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let original = add_error(
        &store,
        "error[E0382]: borrow of moved value: `config` --> /home/ana/work/billing/src/main.rs:31:20",
    )
    .await;

    let found = find_duplicates(
        db.connection(),
        "error[E0382]: borrow of moved value: `config` --> /home/bruno/code/ledger/src/app.rs:112:9",
    )
    .await
    .unwrap();

    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, original);
}

#[tokio::test]
async fn edit_of_an_error_never_checks_for_duplicates() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    add_error(&store, "disk quota exceeded").await;
    let other = add_error(&store, "tls handshake timeout while dialing registry").await;
    let view = store.get(other).await.unwrap();
    let patch: VersionPatch =
        serde_json::from_value(json!({"data": {"message": "disk quota exceeded"}})).unwrap();

    store
        .edit(&ctx(), other, view.version.id, patch)
        .await
        .unwrap();

    let edited = store.get(other).await.unwrap();
    assert_eq!(edited.version.data["message"], json!("disk quota exceeded"));
}

#[tokio::test]
async fn corpus_pairs_are_classified_at_the_threshold() {
    let Some((db, _store)) = setup().await else {
        return;
    };
    let mut classified = 0;
    let mut thinnest_same = f32::MAX;
    let mut closest_different = f32::MIN;
    for block in PAIRS
        .split("\n\n")
        .map(str::trim)
        .filter(|block| !block.is_empty())
    {
        let mut lines = block.lines();
        let verdict = lines.next().unwrap();
        let (left, right) = (lines.next().unwrap(), lines.next().unwrap());
        let (left, right) = (normalize_message(left), normalize_message(right));
        let score = similarity(&db, &left, &right).await;
        let compatible = salient_compatible(&salient_tokens(&left), &salient_tokens(&right));
        let duplicate = score >= DUPLICATE_THRESHOLD && compatible;
        if verdict == "same" {
            thinnest_same = thinnest_same.min(score);
        }
        if verdict == "different" && compatible {
            closest_different = closest_different.max(score);
        }
        assert_eq!(
            duplicate,
            verdict != "different",
            "{verdict} pair scored {score}: {left}"
        );
        classified += 1;
    }

    println!(
        "threshold {DUPLICATE_THRESHOLD}: lowest same pair {thinnest_same}, highest different pair with matching tokens {closest_different}"
    );
    assert_eq!(classified, 35);
}

#[tokio::test]
async fn works_solution_marks_error_solved() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let error = add_error(&store, "linker `cc` not found").await;
    let solution = add_solution(&store, "install base-devel", "workaround").await;
    solve(&store, solution, error).await;
    assert_eq!(status_of(&store, error).await, "open");

    set_status(&store, solution, "works").await;
    assert_eq!(status_of(&store, error).await, "solved");

    set_status(&store, solution, "failed").await;
    assert_eq!(status_of(&store, error).await, "open");

    set_status(&store, solution, "works").await;
    store
        .link(
            &ctx(),
            LinkChange::Remove {
                from: solution,
                to: error,
                kind: "solves".to_string(),
            },
        )
        .await
        .unwrap();
    assert_eq!(status_of(&store, error).await, "open");
}

#[tokio::test]
async fn failed_solutions_keep_error_open() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let error = add_error(&store, "linker `cc` not found").await;
    let failed = add_solution(&store, "clear the cache", "failed").await;
    let workaround = add_solution(&store, "use the musl target", "workaround").await;

    solve(&store, failed, error).await;
    solve(&store, workaround, error).await;

    assert_eq!(status_of(&store, error).await, "open");
}

#[tokio::test]
async fn ignored_error_stays_ignored() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let error = add_error(&store, "linker `cc` not found").await;
    set_status(&store, error, "ignored").await;
    let solution = add_solution(&store, "install base-devel", "works").await;

    solve(&store, solution, error).await;

    assert_eq!(status_of(&store, error).await, "ignored");
}

#[tokio::test]
async fn editing_an_ignored_error_to_open_stops_ignoring_it() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let error = add_error(&store, "linker `cc` not found").await;
    set_status(&store, error, "ignored").await;

    set_status(&store, error, "open").await;

    assert_eq!(status_of(&store, error).await, "open");
}

#[tokio::test]
async fn an_ignored_error_with_a_working_solution_is_solved_when_no_longer_ignored() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let error = add_error(&store, "linker `cc` not found").await;
    set_status(&store, error, "ignored").await;
    let solution = add_solution(&store, "install base-devel", "works").await;
    solve(&store, solution, error).await;
    let view = store.get(error).await.unwrap();
    let patch: VersionPatch = serde_json::from_value(json!({"status": "solved"})).unwrap();
    let by_hand = store.edit(&ctx(), error, view.version.id, patch).await;

    set_status(&store, error, "open").await;

    let Err(CoreError::InvalidArgument(message)) = by_hand else {
        panic!("expected InvalidArgument, got {by_hand:?}");
    };
    assert!(message.contains("ignored"), "{message}");
    assert_eq!(status_of(&store, error).await, "solved");
}

#[tokio::test]
async fn seen_again_counts_logs() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let error = add_error(&store, "linker `cc` not found").await;
    assert_eq!(seen(db.connection(), error).await.unwrap(), (0, None));

    for occurred_at in ["2026-12-10T09:00:00Z", "2026-12-14T18:30:00Z"] {
        let log = add(
            &store,
            json!({"kind": "log", "project": "none", "body": "again", "data": {"level": "info", "occurred_at": occurred_at}}),
        )
        .await;
        store
            .link(
                &ctx(),
                LinkChange::Add {
                    from: log.id,
                    to: error,
                    kind: "seen_again".to_string(),
                },
            )
            .await
            .unwrap();
    }

    let (count, last) = seen(db.connection(), error).await.unwrap();
    assert_eq!(count, 2);
    assert_eq!(last, Some(datetime!(2026-12-14 18:30 UTC)));
}

#[tokio::test]
async fn error_occurred_at_out_of_range_is_refused() {
    let Some((_db, store)) = setup().await else {
        return;
    };

    let refused = store
        .add(
            &ctx(),
            record(json!({
                "kind": "log", "project": "none", "body": "again",
                "data": {"occurred_at": "0000-06-01T00:00:00Z"}
            })),
        )
        .await;

    let Err(CoreError::InvalidData(invalid)) = refused else {
        panic!("expected invalid data, got {refused:?}");
    };
    assert!(
        invalid.errors[0].contains("occurred_at is out of range"),
        "{:?}",
        invalid.errors
    );
}

#[tokio::test]
async fn error_title_defaults_to_the_first_line_of_the_message() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let error = add_error(&store, "linker `cc` not found\nnote: in the build script").await;

    let view = store.get(error).await.unwrap();
    assert_eq!(view.version.title.as_deref(), Some("linker `cc` not found"));

    let patch: VersionPatch =
        serde_json::from_value(json!({"data": {"message": "disk quota exceeded"}})).unwrap();
    store
        .edit(&ctx(), error, view.version.id, patch)
        .await
        .unwrap();
    let edited = store.get(error).await.unwrap();
    assert_eq!(edited.version.title.as_deref(), Some("disk quota exceeded"));
}

#[tokio::test]
async fn untitled_working_solution_is_listed_by_the_first_line_of_its_body() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let error = add_error(&store, "linker `cc` not found").await;
    let solution = add(
        &store,
        json!({"kind": "solution", "project": "none", "status": "works", "body": "install base-devel\nthen retry"}),
    )
    .await
    .id;
    solve(&store, solution, error).await;

    let refused = duplicate_matches(
        store
            .add(
                &ctx(),
                record(json!({"kind": "error", "project": "none", "data": {"message": "linker `cc` not found"}})),
            )
            .await,
    );

    assert_eq!(refused[0].working_solutions, vec!["install base-devel"]);
}

#[tokio::test]
async fn frozen_error_keeps_its_status_and_version() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let error = add_error(&store, "linker `cc` not found").await;
    let before = store.get(error).await.unwrap().version.id;
    store
        .set(&ctx(), error, vec![SetChange::Freeze])
        .await
        .unwrap();
    let solution = add_solution(&store, "install base-devel", "works").await;

    solve(&store, solution, error).await;

    let after = store.get(error).await.unwrap();
    assert_eq!(after.version.id, before);
    assert_eq!(after.version.status.as_deref(), Some("open"));
}

#[tokio::test]
async fn distinct_applies_only_to_errors() {
    let Some((_db, store)) = setup().await else {
        return;
    };

    let log = add(
        &store,
        json!({"kind": "log", "project": "none", "distinct": true, "data": {"level": "info"}}),
    )
    .await;

    let view = store.get(log.id).await.unwrap();
    assert!(view.version.data.get("distinct").is_none());
}

#[tokio::test]
async fn edit_sets_ignored_or_a_project_status_but_never_open_or_solved() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let alpha = add(
        &store,
        json!({"kind": "project", "project": "none", "title": "alpha"}),
    )
    .await
    .id;
    store
        .define(
            &ctx(),
            Definition::Status {
                kind: "error".to_string(),
                project: Some(alpha),
                name: "investigating".to_string(),
                category: Category::Active,
            },
        )
        .await
        .unwrap();
    let error = add(
        &store,
        json!({"kind": "error", "project": "alpha", "data": {"message": "linker `cc` not found"}}),
    )
    .await
    .id;

    let mut refused = Vec::new();
    for status in ["solved", "open"] {
        set_status(&store, error, "investigating").await;
        let view = store.get(error).await.unwrap();
        let patch: VersionPatch = serde_json::from_value(json!({"status": status})).unwrap();
        refused.push(store.edit(&ctx(), error, view.version.id, patch).await);
    }
    let investigating = status_of(&store, error).await;
    set_status(&store, error, "ignored").await;

    for answer in refused {
        let Err(CoreError::InvalidArgument(message)) = answer else {
            panic!("expected InvalidArgument, got {answer:?}");
        };
        assert!(message.contains("ignored"), "{message}");
    }
    assert_eq!(investigating, "investigating");
    assert_eq!(status_of(&store, error).await, "ignored");
}
