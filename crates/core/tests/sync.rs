mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dedoduro_core::clock::Clock;
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::{RecordId, TokenId};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{
    Author, CallContext, FileChange, NewRecord, ProjectArg, SyncBatch, SyncOutcome, SyncResult,
    SyncedDocuments,
};
use dedoduro_core::store::{Definition, HistoryEntry, SetChange, Store, StoreConfig};
use serde_json::{Value, json};
use support::TestDb;
use time::macros::datetime;

const TOKEN: &str = concat!("ghp_", "aB3aB3aB3aB3aB3aB3aB3aB3aB3aB3aB3aB3");
const REMOTE: &str = "git@github.com:x/dedoduro.git";
const PLANS: &str = "docs/superpowers/plans/";
const SPECS: &str = "docs/superpowers/specs/";

fn ticking_clock() -> Clock {
    let ticks = Arc::new(AtomicI64::new(0));
    Arc::new(move || {
        datetime!(2026-12-22 10:00 UTC)
            + time::Duration::seconds(ticks.fetch_add(1, Ordering::SeqCst))
    })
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
        cwd: Some("/home/me/dedoduro".to_string()),
        git_remote: Some(REMOTE.to_string()),
        project: ProjectArg::FromContext,
    }
}

fn record(value: Value) -> NewRecord {
    serde_json::from_value(value).unwrap()
}

async fn add(store: &Store, value: Value) -> RecordId {
    store.add(&ctx(), record(value)).await.unwrap().id
}

async fn setup_with_refs(refs: Value) -> Option<(TestDb, Store, RecordId)> {
    let db = support::database().await?;
    migrate(db.connection()).await.unwrap();
    let store = Store::new(
        db.connection().clone(),
        ticking_clock(),
        StoreConfig::default(),
    );
    let project = add(
        &store,
        json!({"kind": "project", "project": "none", "title": "dedoduro", "refs": refs}),
    )
    .await;
    Some((db, store, project))
}

async fn setup_with_remotes(remotes: &[&str]) -> Option<(TestDb, Store, RecordId)> {
    let refs = remotes
        .iter()
        .map(|remote| json!({"kind": "git", "value": remote}))
        .collect();
    setup_with_refs(refs).await
}

async fn setup() -> Option<(TestDb, Store)> {
    setup_with_remotes(&[REMOTE])
        .await
        .map(|(db, store, _)| (db, store))
}

fn present(path: &str, name: &str, body: &str) -> FileChange {
    FileChange::Present {
        path: path.to_string(),
        name: name.to_string(),
        body: body.to_string(),
        keep_existing: false,
    }
}

fn keeping(name: &str, body: &str) -> FileChange {
    FileChange::Present {
        path: PLANS.to_string(),
        name: name.to_string(),
        body: body.to_string(),
        keep_existing: true,
    }
}

fn deleted(path: &str, name: &str) -> FileChange {
    FileChange::Deleted {
        path: path.to_string(),
        name: name.to_string(),
    }
}

async fn sync(store: &Store, changes: Vec<FileChange>) -> Vec<SyncOutcome> {
    store
        .sync_documents(&ctx(), SyncBatch { changes })
        .await
        .unwrap()
}

async fn one(store: &Store, change: FileChange) -> SyncOutcome {
    let mut outcomes = sync(store, vec![change]).await;
    assert_eq!(outcomes.len(), 1);
    outcomes.remove(0)
}

fn results(outcomes: &[SyncOutcome]) -> Vec<SyncResult> {
    outcomes
        .iter()
        .map(|outcome| outcome.result.clone())
        .collect()
}

fn moved(from_path: &str, from_name: &str) -> SyncResult {
    SyncResult::Moved {
        from_path: from_path.to_string(),
        from_name: from_name.to_string(),
    }
}

async fn version_count(store: &Store, id: RecordId) -> usize {
    store
        .history(id)
        .await
        .unwrap()
        .iter()
        .filter(|entry| matches!(entry, HistoryEntry::Version { .. }))
        .count()
}

async fn status_of(store: &Store, id: RecordId) -> Option<String> {
    store.get(id).await.unwrap().version.status
}

#[tokio::test]
async fn new_file_adds_a_document_with_its_rule_type() {
    let Some((_db, store, project)) = setup_with_remotes(&[REMOTE]).await else {
        return;
    };
    store
        .define(
            &ctx(),
            Definition::TypeRule {
                project: None,
                pattern: "**/docs/superpowers/plans/*.md".to_string(),
                r#type: "plan".to_string(),
            },
        )
        .await
        .unwrap();

    let outcome = one(&store, present(PLANS, "sync.md", "# Sync plan\n")).await;

    assert_eq!(outcome.result, SyncResult::Added);
    assert_eq!(outcome.path, PLANS);
    assert_eq!(outcome.name, "sync.md");
    let view = store.get(outcome.record.unwrap()).await.unwrap();
    assert_eq!(view.kind, "document");
    assert_eq!(view.project, Some(project));
    assert_eq!(view.author.session.as_deref(), Some("session-1"));
    assert_eq!(view.version.path.as_deref(), Some(PLANS));
    assert_eq!(view.version.name.as_deref(), Some("sync.md"));
    assert_eq!(view.version.title.as_deref(), Some("Sync plan"));
    assert_eq!(view.version.status.as_deref(), Some("current"));
    assert_eq!(view.version.type_name.as_deref(), Some("plan"));
}

#[tokio::test]
async fn same_content_adds_no_version() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let added = one(&store, present(PLANS, "a.md", "one")).await;

    let same = one(&store, present(PLANS, "a.md", "one")).await;
    let changed = one(&store, present(PLANS, "a.md", "two")).await;

    assert_eq!(same.result, SyncResult::Unchanged);
    assert_eq!(same.record, added.record);
    assert_eq!(changed.result, SyncResult::Updated);
    assert_eq!(changed.record, added.record);
    assert_eq!(version_count(&store, added.record.unwrap()).await, 2);
}

#[tokio::test]
async fn content_with_a_secret_is_redacted_and_unchanged_on_resend() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let body = format!("token {TOKEN}\n");

    let added = one(&store, present(PLANS, "a.md", &body)).await;
    let again = one(&store, present(PLANS, "a.md", &body)).await;

    assert_eq!(added.redacted, ["github-pat"]);
    assert_eq!(again.result, SyncResult::Unchanged);
    assert_eq!(again.redacted, ["github-pat"]);
    let id = added.record.unwrap();
    assert_eq!(
        store.get(id).await.unwrap().version.body,
        "token [REDACTED:github-pat]\n"
    );
    assert_eq!(version_count(&store, id).await, 1);
}

#[tokio::test]
async fn moved_file_keeps_its_document() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let body = format!("token {TOKEN}\n");
    let added = one(&store, present(PLANS, "a.md", &body)).await;

    let outcomes = sync(
        &store,
        vec![deleted(PLANS, "a.md"), present(SPECS, "b.md", &body)],
    )
    .await;

    assert_eq!(results(&outcomes), [moved(PLANS, "a.md")]);
    assert_eq!(outcomes[0].record, added.record);
    let id = added.record.unwrap();
    let view = store.get(id).await.unwrap();
    assert_eq!(view.version.path.as_deref(), Some(SPECS));
    assert_eq!(view.version.name.as_deref(), Some("b.md"));
    assert_eq!(version_count(&store, id).await, 2);
}

#[tokio::test]
async fn each_deletion_is_the_source_of_one_move() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let added = sync(
        &store,
        vec![
            present(PLANS, "a.md", "same"),
            present(PLANS, "b.md", "same"),
        ],
    )
    .await;
    one(&store, deleted(PLANS, "a.md")).await;

    let outcomes = sync(
        &store,
        vec![
            present(SPECS, "one.md", "same"),
            present(SPECS, "two.md", "same"),
            present(SPECS, "three.md", "same"),
            deleted(PLANS, "a.md"),
            deleted(PLANS, "b.md"),
        ],
    )
    .await;

    assert_eq!(
        results(&outcomes),
        [
            moved(PLANS, "a.md"),
            moved(PLANS, "b.md"),
            SyncResult::Added
        ]
    );
    assert_eq!(outcomes[0].record, added[0].record);
    assert_eq!(outcomes[1].record, added[1].record);
    assert_eq!(
        status_of(&store, added[0].record.unwrap()).await.as_deref(),
        Some("current")
    );
}

#[tokio::test]
async fn resending_a_batch_changes_nothing() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let added = one(&store, present(PLANS, "a.md", "moving")).await;
    let batch = vec![
        present(SPECS, "b.md", "moving"),
        deleted(PLANS, "a.md"),
        present(PLANS, "c.md", "new"),
    ];
    let first = sync(&store, batch.clone()).await;

    let second = sync(&store, batch).await;

    assert_eq!(results(&first), [moved(PLANS, "a.md"), SyncResult::Added]);
    assert_eq!(
        results(&second),
        [
            SyncResult::Unchanged,
            SyncResult::Missing,
            SyncResult::Unchanged
        ]
    );
    assert_eq!(version_count(&store, added.record.unwrap()).await, 2);
    assert_eq!(version_count(&store, first[1].record.unwrap()).await, 1);
}

#[tokio::test]
async fn repeated_changes_to_one_file_are_applied_in_order() {
    let Some((_db, store)) = setup().await else {
        return;
    };

    let written = sync(
        &store,
        vec![
            present(PLANS, "a.md", "first"),
            present(PLANS, "a.md", "second"),
        ],
    )
    .await;
    let removed = sync(
        &store,
        vec![present(PLANS, "b.md", "body"), deleted(PLANS, "b.md")],
    )
    .await;
    let restored = sync(
        &store,
        vec![deleted(PLANS, "c.md"), present(PLANS, "c.md", "body")],
    )
    .await;

    assert_eq!(results(&written), [SyncResult::Added, SyncResult::Updated]);
    let id = written[0].record.unwrap();
    assert_eq!(store.get(id).await.unwrap().version.body, "second");
    assert_eq!(results(&removed), [SyncResult::Added, SyncResult::Obsolete]);
    assert_eq!(results(&restored), [SyncResult::Missing, SyncResult::Added]);
}

#[tokio::test]
async fn deleted_file_marks_obsolete_and_return_makes_it_current() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let added = one(&store, present(PLANS, "a.md", "body")).await;
    let id = added.record.unwrap();

    let removed = one(&store, deleted(PLANS, "a.md")).await;
    assert_eq!(removed.result, SyncResult::Obsolete);
    assert_eq!(removed.record, added.record);
    assert_eq!(status_of(&store, id).await.as_deref(), Some("obsolete"));

    let again = one(&store, deleted(PLANS, "a.md")).await;
    assert_eq!(again.result, SyncResult::Unchanged);

    let back = one(&store, present(PLANS, "a.md", "body")).await;
    assert_eq!(back.result, SyncResult::Updated);
    assert_eq!(back.record, added.record);
    assert_eq!(status_of(&store, id).await.as_deref(), Some("current"));

    let unknown = one(&store, deleted(PLANS, "never.md")).await;
    assert_eq!(unknown.result, SyncResult::Missing);
    assert_eq!(unknown.record, None);
}

#[tokio::test]
async fn frozen_document_is_reported_not_written() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let added = one(&store, present(PLANS, "a.md", "body")).await;
    let id = added.record.unwrap();
    store
        .set(&ctx(), id, vec![SetChange::Freeze])
        .await
        .unwrap();

    let written = one(&store, present(PLANS, "a.md", "other")).await;
    let removed = one(&store, deleted(PLANS, "a.md")).await;
    let copied = sync(
        &store,
        vec![deleted(PLANS, "a.md"), present(SPECS, "b.md", "body")],
    )
    .await;

    assert_eq!(written.result, SyncResult::Frozen);
    assert_eq!(written.record, added.record);
    assert_eq!(removed.result, SyncResult::Frozen);
    assert_eq!(results(&copied), [SyncResult::Frozen, SyncResult::Added]);
    assert_eq!(store.get(id).await.unwrap().version.body, "body");
    assert_eq!(version_count(&store, id).await, 1);
}

#[tokio::test]
async fn frozen_document_with_the_same_text_is_unchanged() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let body = format!("token: {TOKEN}");
    let added = one(&store, present(PLANS, "a.md", &body)).await;
    let id = added.record.unwrap();
    store
        .set(&ctx(), id, vec![SetChange::Freeze])
        .await
        .unwrap();

    let same = one(&store, present(PLANS, "a.md", &body)).await;
    let kept = sync(&store, vec![keeping("a.md", &body)]).await;

    assert_eq!(same.result, SyncResult::Unchanged);
    assert_eq!(same.record, added.record);
    assert_eq!(same.redacted, ["github-pat"]);
    assert_eq!(results(&kept), [SyncResult::Unchanged]);
    assert_eq!(version_count(&store, id).await, 1);
}

#[tokio::test]
async fn obsolete_frozen_document_with_the_same_text_stays_frozen() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let added = one(&store, present(PLANS, "a.md", "body")).await;
    let id = added.record.unwrap();
    one(&store, deleted(PLANS, "a.md")).await;
    store
        .set(&ctx(), id, vec![SetChange::Freeze])
        .await
        .unwrap();

    let same = one(&store, present(PLANS, "a.md", "body")).await;

    assert_eq!(same.result, SyncResult::Frozen);
    assert_eq!(status_of(&store, id).await.as_deref(), Some("obsolete"));
}

#[tokio::test]
async fn keeping_existing_documents_writes_only_what_is_new() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let secret = "key: sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789abcdefghij";
    let current = one(&store, present(PLANS, "a.md", "newer"))
        .await
        .record
        .unwrap();
    one(&store, present(PLANS, "s.md", secret)).await;
    let gone = one(&store, present(PLANS, "o.md", "body"))
        .await
        .record
        .unwrap();
    one(&store, deleted(PLANS, "o.md")).await;
    let frozen = one(&store, present(PLANS, "f.md", "body"))
        .await
        .record
        .unwrap();
    store
        .set(&ctx(), frozen, vec![SetChange::Freeze])
        .await
        .unwrap();

    let outcomes = sync(
        &store,
        vec![
            keeping("a.md", "older"),
            keeping("s.md", secret),
            keeping("o.md", "body"),
            keeping("f.md", "other"),
            keeping("n.md", "new"),
        ],
    )
    .await;

    assert_eq!(
        results(&outcomes),
        [
            SyncResult::Kept,
            SyncResult::Unchanged,
            SyncResult::Kept,
            SyncResult::Frozen,
            SyncResult::Added
        ]
    );
    assert_eq!(outcomes[0].record, Some(current));
    assert_eq!(store.get(current).await.unwrap().version.body, "newer");
    assert_eq!(version_count(&store, current).await, 1);
    assert_eq!(status_of(&store, gone).await.as_deref(), Some("obsolete"));
}

#[tokio::test]
async fn keeping_one_change_of_a_batch_leaves_the_others_to_be_written() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    sync(
        &store,
        vec![
            present(PLANS, "a.md", "newer"),
            present(PLANS, "b.md", "old"),
        ],
    )
    .await;

    let outcomes = sync(
        &store,
        vec![keeping("a.md", "older"), present(PLANS, "b.md", "new")],
    )
    .await;

    assert_eq!(results(&outcomes), [SyncResult::Kept, SyncResult::Updated]);
}

#[tokio::test]
async fn paths_outside_docs_superpowers_are_refused() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let unsyncable = [
        ("docs/", "a.md"),
        ("", "a.md"),
        (PLANS, "a.txt"),
        ("docs/superpowers/../../", "a.md"),
        ("docs/superpowers/./", "a.md"),
        ("docs/superpowers//", "a.md"),
        ("docs/superpowers/..\\..\\/", "a.md"),
        (PLANS, "../a.md"),
        (PLANS, "x\\a.md"),
        (PLANS, "a\n.md"),
        (PLANS, ".a.md"),
    ];

    for (path, name) in unsyncable {
        for change in [present(path, name, "secret body"), deleted(path, name)] {
            let outcome = one(&store, change).await;
            let SyncResult::Refused { reason } = outcome.result else {
                panic!("{path:?} {name:?}: {:?}", outcome.result);
            };
            assert!(!reason.contains("secret body"), "{reason}");
            assert_eq!(outcome.record, None);
        }
    }
    let listed = store.synced_documents(&ctx(), false).await.unwrap();
    assert!(listed.documents.is_empty());
}

#[tokio::test]
async fn a_change_the_store_rejects_is_refused_and_the_rest_apply() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    add(
        &store,
        json!({"kind": "note", "path": PLANS, "name": "taken.md", "body": "a note"}),
    )
    .await;
    let added = one(&store, present(PLANS, "a.md", "body")).await;

    let outcomes = sync(
        &store,
        vec![
            present(PLANS, "taken.md", "body"),
            deleted(PLANS, "a.md"),
            present(PLANS, "b.md", "other"),
        ],
    )
    .await;

    let SyncResult::Refused { reason } = &outcomes[0].result else {
        panic!("{:?}", outcomes[0].result);
    };
    assert_eq!(
        reason,
        "name taken.md is already taken in docs/superpowers/plans/"
    );
    assert_eq!(
        results(&outcomes[1..]),
        [SyncResult::Obsolete, SyncResult::Added]
    );
    assert_eq!(outcomes[1].record, added.record);
}

#[tokio::test]
async fn a_body_with_a_nul_character_is_refused_and_the_rest_apply() {
    let Some((_db, store)) = setup().await else {
        return;
    };

    let outcomes = sync(
        &store,
        vec![
            present(PLANS, "a.md", "good"),
            present(PLANS, "b.md", "bad\0body"),
            present(PLANS, "c.md", "good too"),
        ],
    )
    .await;

    assert_eq!(
        results(&outcomes),
        [
            SyncResult::Added,
            SyncResult::Refused {
                reason: "the content has a NUL character".to_string()
            },
            SyncResult::Added
        ]
    );
}

#[tokio::test]
async fn one_repository_written_two_ways_adds_no_prefix() {
    let https = "https://github.com/x/dedoduro";
    let Some((_db, store, _)) = setup_with_remotes(&[REMOTE, https]).await else {
        return;
    };

    let added = one(&store, present(PLANS, "a.md", "body")).await;

    let view = store.get(added.record.unwrap()).await.unwrap();
    assert_eq!(view.version.path.as_deref(), Some(PLANS));
}

#[tokio::test]
async fn only_the_project_own_repositories_count_for_the_prefix() {
    let Some((_db, store, _)) = setup_with_remotes(&[]).await else {
        return;
    };
    for (title, refs) in [
        (
            "diary",
            json!([
                {"kind": "git", "value": REMOTE},
                {"kind": "path", "value": "~/dedoduro"}
            ]),
        ),
        (
            "other",
            json!([{"kind": "git", "value": "git@github.com:x/other.git"}]),
        ),
    ] {
        add(
            &store,
            json!({"kind": "project", "project": "none", "title": title, "refs": refs}),
        )
        .await;
    }

    let added = one(&store, present(PLANS, "a.md", "body")).await;

    let view = store.get(added.record.unwrap()).await.unwrap();
    assert_eq!(view.version.path.as_deref(), Some(PLANS));
}

#[tokio::test]
async fn project_with_two_repositories_prefixes_the_path() {
    let other = "git@github.com:x/dedoduro-web.git";
    let Some((_db, store, _)) = setup_with_remotes(&[REMOTE, other]).await else {
        return;
    };
    add(
        &store,
        json!({"kind": "document", "path": PLANS, "name": "old.md", "body": "old"}),
    )
    .await;

    let added = one(&store, present(PLANS, "a.md", "body")).await;
    let untouched = one(&store, deleted(PLANS, "old.md")).await;

    let view = store.get(added.record.unwrap()).await.unwrap();
    assert_eq!(
        view.version.path.as_deref(),
        Some("dedoduro/docs/superpowers/plans/")
    );
    assert_eq!(added.path, PLANS);
    assert_eq!(untouched.result, SyncResult::Missing);
    let listed = store
        .synced_documents(&ctx(), false)
        .await
        .unwrap()
        .documents;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, PLANS);
    assert_eq!(listed[0].name, "a.md");
}

#[tokio::test]
async fn unknown_repository_is_no_project() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let elsewhere = CallContext {
        git_remote: Some("git@github.com:x/other.git".to_string()),
        ..ctx()
    };
    let batch = SyncBatch {
        changes: vec![present(PLANS, "a.md", "body")],
    };

    let synced = store.sync_documents(&elsewhere, batch).await;
    let listed = store.synced_documents(&elsewhere, false).await;

    assert!(matches!(synced, Err(CoreError::NoProject { .. })));
    assert!(matches!(listed, Err(CoreError::NoProject { .. })));
}

fn at(cwd: &str, remote: Option<&str>) -> CallContext {
    CallContext {
        cwd: Some(cwd.to_string()),
        git_remote: remote.map(str::to_string),
        ..ctx()
    }
}

async fn refusal(store: &Store, caller: &CallContext) -> String {
    let changes = vec![present(PLANS, "a.md", "other"), deleted(PLANS, "b.md")];
    let synced = store.sync_documents(caller, SyncBatch { changes }).await;
    let listed = store.synced_documents(caller, false).await;

    let Err(CoreError::UnclearRepository(problem)) = synced else {
        panic!("{synced:?}");
    };
    assert!(
        matches!(&listed, Err(CoreError::UnclearRepository(found)) if *found == problem),
        "{listed:?}"
    );
    problem.to_string()
}

#[tokio::test]
async fn a_remote_that_is_not_a_git_ref_of_the_project_is_refused() {
    let path = json!({"kind": "path", "value": "~/work"});
    let listed = json!({"kind": "git", "value": REMOTE});
    for refs in [json!([path, listed]), json!([path])] {
        let Some((_db, store, _)) = setup_with_refs(refs).await else {
            return;
        };
        let mut documents = Vec::new();
        for name in ["a.md", "b.md"] {
            let document = json!({"kind": "document", "project": "dedoduro", "path": PLANS, "name": name, "body": "mine"});
            documents.push(add(&store, document).await);
        }

        for caller in [
            at("~/work", Some("git@github.com:x/web.git")),
            at("~/work/web", Some("git@github.com:x/web.git")),
            at("~/work/web", Some("/srv/git/web.git")),
        ] {
            let message = refusal(&store, &caller).await;
            assert!(
                message.starts_with("add this repository's `git` ref to the project dedoduro"),
                "{message}"
            );
        }

        for document in documents {
            assert_eq!(version_count(&store, document).await, 1);
        }
    }
}

#[tokio::test]
async fn a_repository_without_a_remote_syncs_when_its_folder_is_the_whole_project() {
    let refs = json!([{"kind": "path", "value": "~/work/"}]);
    let Some((_db, store, _)) = setup_with_refs(refs).await else {
        return;
    };
    let caller = at("~/work", None);
    let changes = vec![present(PLANS, "a.md", "body")];

    let synced = store
        .sync_documents(&caller, SyncBatch { changes })
        .await
        .unwrap();
    let listed = store
        .synced_documents(&caller, false)
        .await
        .unwrap()
        .documents;

    assert_eq!(results(&synced), [SyncResult::Added]);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].path, PLANS);
    refusal(&store, &at("~/work/web", None)).await;
}

#[tokio::test]
async fn a_repository_without_a_remote_is_refused_when_the_project_may_have_others() {
    let folder = json!({"kind": "path", "value": "~/work"});
    let other = json!({"kind": "path", "value": "~/other"});
    let listed = json!({"kind": "git", "value": REMOTE});
    for refs in [json!([folder, other]), json!([folder, listed])] {
        let Some((_db, store, _)) = setup_with_refs(refs).await else {
            return;
        };

        let message = refusal(&store, &at("~/work", None)).await;

        assert!(message.contains("`origin` remote"), "{message}");
        assert!(
            message.contains("the project dedoduro its `git` ref"),
            "{message}"
        );
    }
}

#[tokio::test]
async fn git_refs_that_share_a_repository_name_are_refused_and_the_others_sync() {
    let remotes = [
        "git@github.com:a/billing.git",
        "https://user:hunter2@github.com/b/billing",
        "git@github.com:a/web.git",
    ];
    let Some((_db, store, _)) = setup_with_remotes(&remotes).await else {
        return;
    };

    for remote in &remotes[..2] {
        let message = refusal(&store, &at("~/billing", Some(remote))).await;
        assert!(
            message.contains("github.com/a/billing and github.com/b/billing"),
            "{message}"
        );
        assert!(!message.contains("hunter2"), "{message}");
    }
    let changes = vec![present(PLANS, "a.md", "body")];
    let web = at("~/web", Some(remotes[2]));
    let synced = store.sync_documents(&web, SyncBatch { changes }).await;
    let view = store.get(synced.unwrap()[0].record.unwrap()).await.unwrap();
    assert_eq!(
        view.version.path.as_deref(),
        Some("web/docs/superpowers/plans/")
    );
}

fn summary(listed: &SyncedDocuments) -> Vec<(&str, &str, &str, bool, bool)> {
    listed
        .documents
        .iter()
        .map(|document| {
            (
                document.path.as_str(),
                document.name.as_str(),
                document.body.as_str(),
                document.redacted,
                document.obsolete,
            )
        })
        .collect()
}

#[tokio::test]
async fn pull_lists_documents_with_prefix_stripped_and_flags() {
    let other = "git@github.com:x/dedoduro-web.git";
    let Some((_db, store, _)) = setup_with_remotes(&[REMOTE, other]).await else {
        return;
    };
    let body = format!("token {TOKEN}\n");
    let outcomes = sync(
        &store,
        vec![
            present(SPECS, "a.md", "spec"),
            present(PLANS, "b.md", &body),
            present(PLANS, "gone.md", "gone"),
            deleted(PLANS, "gone.md"),
            present(PLANS, "a.md", "plan"),
        ],
    )
    .await;
    for (path, name) in [
        ("dedoduro/notes/", "a.md"),
        ("dedoduro-web/docs/superpowers/plans/", "a.md"),
        ("dedoduro/docs/superpowers/plans/", "../../escape.md"),
        ("dedoduro/docs/superpowers/plans/", "script.sh"),
    ] {
        for (name, status) in [
            (name.to_string(), "current"),
            (format!("old-{name}"), "obsolete"),
        ] {
            add(
                &store,
                json!({"kind": "document", "path": path, "name": name, "status": status, "body": "not synced"}),
            )
            .await;
        }
    }

    let current = store.synced_documents(&ctx(), false).await.unwrap();
    let all = store.synced_documents(&ctx(), true).await.unwrap();

    let (plan, secret, gone, spec) = (
        (PLANS, "a.md", "plan", false, false),
        (PLANS, "b.md", "token [REDACTED:github-pat]\n", true, false),
        (PLANS, "gone.md", "gone", false, true),
        (SPECS, "a.md", "spec", false, false),
    );
    assert_eq!(summary(&current), [plan, secret, spec]);
    assert_eq!(summary(&all), [plan, secret, gone, spec]);
    assert_eq!((current.obsolete, all.obsolete), (1, 1));
    assert_eq!(Some(current.documents[0].record), outcomes[4].record);
}
