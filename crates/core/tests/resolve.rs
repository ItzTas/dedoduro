mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dedoduro_core::clock::Clock;
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::{RecordId, TokenId};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{Author, CallContext, NewRecord, ProjectArg};
use dedoduro_core::store::{ListQuery, SetChange, Store, StoreConfig};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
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

fn ctx(session: &str, cwd: &str, git_remote: Option<&str>) -> CallContext {
    CallContext {
        author: Author {
            token: "01939a4e-0000-7000-8000-000000000001"
                .parse::<TokenId>()
                .unwrap(),
            label: "laptop".to_string(),
            session: Some(session.to_string()),
            agent: Some("claude-code".to_string()),
        },
        cwd: Some(cwd.to_string()),
        git_remote: git_remote.map(str::to_string),
        project: ProjectArg::FromContext,
    }
}

fn record(value: Value) -> NewRecord {
    serde_json::from_value(value).unwrap()
}

async fn project(store: &Store, title: &str, refs: Value) -> RecordId {
    store
        .add(
            &ctx("setup", "~/setup", None),
            record(json!({"kind": "project", "project": "none", "title": title, "refs": refs})),
        )
        .await
        .unwrap()
        .id
}

async fn note(
    store: &Store,
    ctx: &CallContext,
    project: Option<&str>,
) -> Result<RecordId, CoreError> {
    let mut value = json!({"kind": "note", "body": "something"});
    if let Some(project) = project {
        value["project"] = json!(project);
    }
    store
        .add(ctx, record(value))
        .await
        .map(|written| written.id)
}

async fn project_of(db: &TestDb, id: RecordId) -> Option<String> {
    db.connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!("SELECT project::text FROM records WHERE id = '{id}'"),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index::<Option<String>>(0)
        .unwrap()
}

async fn row_counts(db: &TestDb) -> Vec<i64> {
    let mut counts = Vec::new();
    for table in [
        "records",
        "record_versions",
        "record_current",
        "record_tags",
        "record_refs",
        "links",
        "events",
        "session_choices",
        "statuses",
        "type_rules",
    ] {
        let count = db
            .connection()
            .query_one_raw(Statement::from_string(
                DbBackend::Postgres,
                format!("SELECT count(*) FROM {table}"),
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get_by_index::<i64>(0)
            .unwrap();
        counts.push(count);
    }
    counts
}

#[tokio::test]
async fn most_specific_path_wins() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let wide = project(
        &store,
        "wide",
        json!([{"kind": "path", "value": "~/Workspace/"}]),
    )
    .await;
    let narrow = project(
        &store,
        "narrow",
        json!([{"kind": "path", "value": "~/Workspace/a"}]),
    )
    .await;
    project(
        &store,
        "lookalike",
        json!([{"kind": "path", "value": "~/Workspace/abc"}]),
    )
    .await;

    let inside = note(&store, &ctx("s", "~/Workspace/a/src/", None), None)
        .await
        .unwrap();
    let outside = note(&store, &ctx("s", "~/Workspace/b", None), None)
        .await
        .unwrap();

    assert_eq!(project_of(&db, inside).await, Some(narrow.to_string()));
    assert_eq!(project_of(&db, outside).await, Some(wide.to_string()));
}

#[tokio::test]
async fn git_remote_matches_after_normalising() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let repo = project(
        &store,
        "repo",
        json!([{"kind": "git", "value": "https://github.com/x/y"}]),
    )
    .await;

    let id = note(
        &store,
        &ctx("s", "~/anywhere", Some("git@github.com:x/y.git")),
        None,
    )
    .await
    .unwrap();

    assert_eq!(project_of(&db, id).await, Some(repo.to_string()));
}

#[tokio::test]
async fn ambiguous_folder_lists_candidates() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let first = project(
        &store,
        "first",
        json!([{"kind": "path", "value": "~/Workspace/shared"}]),
    )
    .await;
    let second = project(
        &store,
        "second",
        json!([{"kind": "path", "value": "~/Workspace/shared"}]),
    )
    .await;

    let error = note(&store, &ctx("s", "~/Workspace/shared", None), None)
        .await
        .unwrap_err();

    let CoreError::AmbiguousProject { mut candidates } = error else {
        panic!("expected AmbiguousProject, got {error:?}");
    };
    candidates.sort();
    let mut expected = vec![(first, "first".to_string()), (second, "second".to_string())];
    expected.sort();
    assert_eq!(candidates, expected);
}

#[tokio::test]
async fn explicit_project_after_ambiguity_is_remembered_for_session_and_folder() {
    let Some((db, store)) = setup().await else {
        return;
    };
    project(
        &store,
        "alpha",
        json!([{"kind": "path", "value": "~/Workspace/shared"}]),
    )
    .await;
    let beta = project(
        &store,
        "beta",
        json!([{"kind": "path", "value": "~/Workspace/shared"}]),
    )
    .await;
    let here = ctx("session-1", "~/Workspace/shared", None);

    note(&store, &here, Some("beta")).await.unwrap();
    let remembered = note(&store, &here, None).await.unwrap();
    let other_session = note(&store, &ctx("session-2", "~/Workspace/shared", None), None).await;
    let other_folder = note(
        &store,
        &ctx("session-1", "~/Workspace/shared/sub", None),
        None,
    )
    .await;

    assert_eq!(project_of(&db, remembered).await, Some(beta.to_string()));
    assert!(matches!(
        other_session,
        Err(CoreError::AmbiguousProject { .. })
    ));
    assert!(matches!(
        other_folder,
        Err(CoreError::AmbiguousProject { .. })
    ));
}

#[tokio::test]
async fn unmatched_folder_refuses_write() {
    let Some((db, store)) = setup().await else {
        return;
    };
    project(
        &store,
        "known",
        json!([{"kind": "path", "value": "~/Workspace/known"}]),
    )
    .await;
    let before = row_counts(&db).await;

    let error = note(&store, &ctx("s", "~/elsewhere", None), None)
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        CoreError::NoProject { cwd: Some(ref cwd) } if cwd == "~/elsewhere"
    ));
    assert_eq!(row_counts(&db).await, before);
}

#[tokio::test]
async fn project_none_writes_to_personal_diary() {
    let Some((db, store)) = setup().await else {
        return;
    };

    let id = note(&store, &ctx("s", "~/elsewhere", None), Some("none"))
        .await
        .unwrap();

    assert_eq!(project_of(&db, id).await, None);
}

#[tokio::test]
async fn project_name_is_case_insensitive() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let named = project(&store, "Dedoduro", json!([])).await;

    let id = note(&store, &ctx("s", "~/elsewhere", None), Some("dEDOduro"))
        .await
        .unwrap();
    let missing = note(&store, &ctx("s", "~/elsewhere", None), Some("nothing")).await;

    assert_eq!(project_of(&db, id).await, Some(named.to_string()));
    assert!(matches!(
        missing,
        Err(CoreError::UnknownProject { ref name, ref known }) if name == "nothing" && known == &["Dedoduro"]
    ));
}

#[tokio::test]
async fn project_names_are_unique_ignoring_case() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    project(&store, "Dedoduro", json!([])).await;

    let error = store
        .add(
            &ctx("s", "~/setup", None),
            record(json!({"kind": "project", "project": "none", "title": "DEDODURO"})),
        )
        .await
        .unwrap_err();

    assert!(matches!(error, CoreError::NameTaken { ref name, .. } if name == "DEDODURO"));
}

#[tokio::test]
async fn list_from_unmatched_folder_covers_every_project() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    project(&store, "one", json!([])).await;
    project(&store, "two", json!([])).await;
    let one = note(&store, &ctx("s", "~/elsewhere", None), Some("one"))
        .await
        .unwrap();
    let two = note(&store, &ctx("s", "~/elsewhere", None), Some("two"))
        .await
        .unwrap();

    let page = store
        .list(&ctx("s", "~/elsewhere", None), ListQuery::default())
        .await
        .unwrap();

    let mut ids: Vec<RecordId> = page.items.iter().map(|item| item.id).collect();
    ids.sort();
    let mut expected = vec![one, two];
    expected.sort();
    assert_eq!(ids, expected);
}

#[tokio::test]
async fn explicit_project_is_not_remembered_without_a_tie() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let wide = project(
        &store,
        "wide",
        json!([{"kind": "path", "value": "~/Workspace"}]),
    )
    .await;
    let narrow = project(
        &store,
        "narrow",
        json!([{"kind": "path", "value": "~/Workspace/a"}]),
    )
    .await;
    let here = ctx("s", "~/Workspace/a/src", None);

    let explicit = note(&store, &here, Some("wide")).await.unwrap();
    let implicit = note(&store, &here, None).await.unwrap();

    assert_eq!(project_of(&db, explicit).await, Some(wide.to_string()));
    assert_eq!(project_of(&db, implicit).await, Some(narrow.to_string()));
}

#[tokio::test]
async fn path_and_git_for_different_projects_are_ambiguous() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let by_path = project(
        &store,
        "by-path",
        json!([{"kind": "path", "value": "~/Workspace/a"}]),
    )
    .await;
    let by_git = project(
        &store,
        "by-git",
        json!([{"kind": "git", "value": "https://github.com/x/y"}]),
    )
    .await;

    let error = note(
        &store,
        &ctx("s", "~/Workspace/a", Some("git@github.com:x/y.git")),
        None,
    )
    .await
    .unwrap_err();

    let CoreError::AmbiguousProject { mut candidates } = error else {
        panic!("expected AmbiguousProject, got {error:?}");
    };
    candidates.sort();
    let mut expected = vec![
        (by_path, "by-path".to_string()),
        (by_git, "by-git".to_string()),
    ];
    expected.sort();
    assert_eq!(candidates, expected);
}

#[tokio::test]
async fn path_and_git_for_the_same_project_resolve_to_it() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let both = project(
        &store,
        "both",
        json!([
            {"kind": "path", "value": "~/Workspace/a"},
            {"kind": "git", "value": "https://github.com/x/y"}
        ]),
    )
    .await;

    let id = note(
        &store,
        &ctx("s", "~/Workspace/a", Some("https://github.com/x/y")),
        None,
    )
    .await
    .unwrap();

    assert_eq!(project_of(&db, id).await, Some(both.to_string()));
}

#[tokio::test]
async fn git_reference_stored_normalised_matches_other_remote_forms() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let repo = project(
        &store,
        "repo",
        json!([{"kind": "git", "value": "github.com/x/y"}]),
    )
    .await;

    for remote in ["https://github.com/x/y.git", "git@github.com:x/y.git"] {
        let id = note(&store, &ctx("s", "~/anywhere", Some(remote)), None)
            .await
            .unwrap();
        assert_eq!(
            project_of(&db, id).await,
            Some(repo.to_string()),
            "{remote}"
        );
    }
}

#[tokio::test]
async fn bare_normalised_remote_matches_a_url_reference() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let repo = project(
        &store,
        "repo",
        json!([{"kind": "git", "value": "https://github.com/x/y.git"}]),
    )
    .await;

    let id = note(
        &store,
        &ctx("s", "~/anywhere", Some("github.com/x/y")),
        None,
    )
    .await
    .unwrap();

    assert_eq!(project_of(&db, id).await, Some(repo.to_string()));
}

#[tokio::test]
async fn path_refs_under_a_home_folder_must_use_the_tilde_form() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let setup = ctx("setup", "~/setup", None);
    let alpha = project(
        &store,
        "alpha",
        json!([{"kind": "path", "value": "~/Workspace/alpha"}]),
    )
    .await;

    let mut refused = Vec::new();
    for (folder, expected) in [
        ("/home/someone/Workspace/beta", "~/Workspace/beta"),
        ("/Users/someone/Workspace/beta", "~/Workspace/beta"),
    ] {
        let added = store
            .add(
                &setup,
                record(json!({
                    "kind": "project", "project": "none", "title": "beta",
                    "refs": [{"kind": "path", "value": folder}]
                })),
            )
            .await;
        let changed = store
            .set(
                &setup,
                alpha,
                vec![SetChange::Refs {
                    add: vec![
                        serde_json::from_value(json!({"kind": "path", "value": folder})).unwrap(),
                    ],
                    remove: Vec::new(),
                }],
            )
            .await;
        refused.push((added.map(|written| written.id), changed, expected));
    }
    let outside = project(
        &store,
        "gamma",
        json!([{"kind": "path", "value": "/srv/gamma"}]),
    )
    .await;

    for (added, changed, expected) in refused {
        for error in [added.unwrap_err(), changed.unwrap_err()] {
            let CoreError::InvalidArgument(message) = error else {
                panic!("expected InvalidArgument, got {error:?}");
            };
            assert!(message.contains(expected), "{message}");
        }
    }
    let found = note(&store, &ctx("s-1", "/srv/gamma/src", None), None)
        .await
        .unwrap();
    assert_eq!(project_of(&db, found).await, Some(outside.to_string()));
    let alpha_refs = store.get(alpha).await.unwrap().refs;
    assert_eq!(alpha_refs.len(), 1);
}
