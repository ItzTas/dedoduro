mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dedoduro_core::clock::Clock;
use dedoduro_core::error::CoreError;
use dedoduro_core::files;
use dedoduro_core::ids::{RecordId, TokenId, VersionId};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{Author, CallContext, NewRecord, ProjectArg, VersionPatch};
use dedoduro_core::store::{Store, StoreConfig};
use sea_orm::{ConnectionTrait, DbBackend, Statement, TransactionTrait};
use serde_json::{Value, json};
use support::TestDb;
use time::macros::datetime;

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
        project: ProjectArg::FromContext,
    }
}

fn record(value: Value) -> NewRecord {
    serde_json::from_value(value).unwrap()
}

fn patch(value: Value) -> VersionPatch {
    serde_json::from_value(value).unwrap()
}

async fn run(db: &TestDb, sql: String) {
    db.connection()
        .execute_raw(Statement::from_string(DbBackend::Postgres, sql))
        .await
        .unwrap();
}

async fn file_record(db: &TestDb, store: &Store, sizes: &[u64]) -> (RecordId, VersionId) {
    let first = store
        .add(
            &ctx(),
            record(json!({"kind": "note", "project": "none", "title": "report.txt"})),
        )
        .await
        .unwrap();
    let mut version = first.version;
    for size in &sizes[1..] {
        version = store
            .edit(
                &ctx(),
                first.id,
                version,
                patch(json!({"body": format!("revision {size}")})),
            )
            .await
            .unwrap()
            .version;
    }
    run(
        db,
        format!("UPDATE records SET kind = 'file' WHERE id = '{}'", first.id),
    )
    .await;
    for (index, size) in sizes.iter().enumerate() {
        run(
            db,
            format!(
                "UPDATE record_versions SET data = '{{\"key\": \"{}/{index}\", \"mime\": \"text/plain\", \"size\": {size}}}' WHERE record_id = '{}' AND body = '{}'",
                first.id,
                first.id,
                if index == 0 {
                    String::new()
                } else {
                    format!("revision {size}")
                }
            ),
        )
        .await;
    }
    (first.id, version)
}

#[tokio::test]
async fn quota_counts_every_version() {
    let Some((db, store)) = setup().await else {
        return;
    };
    assert_eq!(files::quota_used(db.connection()).await.unwrap(), 0);
    file_record(&db, &store, &[100, 250]).await;
    file_record(&db, &store, &[7]).await;

    let used = files::quota_used(db.connection()).await.unwrap();

    assert_eq!(used, 357);
}

#[tokio::test]
async fn add_file_directly_is_refused() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let input = record(json!({
        "kind": "file",
        "project": "none",
        "title": "report.txt",
        "data": {"key": "a/b", "mime": "text/plain", "size": 3, "sha256": "0a"}
    }));

    let refused = store.add(&ctx(), input).await.unwrap_err();

    assert!(matches!(refused, CoreError::FileNeedsUpload));
}

#[tokio::test]
async fn edit_file_data_is_refused_but_rename_works() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let (id, version) = file_record(&db, &store, &[100]).await;

    let refused = store
        .edit(
            &ctx(),
            id,
            version,
            patch(json!({"data": {"key": "a/b", "mime": "text/plain", "size": 1, "sha256": "0a"}})),
        )
        .await
        .unwrap_err();
    let renamed = store
        .edit(&ctx(), id, version, patch(json!({"title": "renamed.txt"})))
        .await
        .unwrap();

    assert!(matches!(refused, CoreError::FileNeedsUpload));
    assert_ne!(renamed.version, version);
}

#[tokio::test]
async fn deletion_queue_round_trip() {
    let Some((db, _store)) = setup().await else {
        return;
    };
    let keys = vec!["r1/v1".to_string(), "r1/v2".to_string()];
    let txn = db.connection().begin().await.unwrap();
    files::queue_deletion(&txn, &keys).await.unwrap();
    files::queue_deletion(&txn, &keys[..1]).await.unwrap();
    txn.commit().await.unwrap();

    let due = files::due_deletions(db.connection(), 10).await.unwrap();
    files::deletion_failed(db.connection(), "r1/v1", "bucket unreachable")
        .await
        .unwrap();
    let after_failure = files::due_deletions(db.connection(), 10).await.unwrap();
    files::deleted(db.connection(), "r1/v2").await.unwrap();
    let remaining = files::due_deletions(db.connection(), 10).await.unwrap();
    let limited = files::due_deletions(db.connection(), 0).await.unwrap();

    assert_eq!(due.len(), 2);
    assert_eq!(after_failure, ["r1/v2", "r1/v1"]);
    assert_eq!(remaining, ["r1/v1"]);
    assert!(limited.is_empty());
}
