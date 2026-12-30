mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dedoduro_core::clock::Clock;
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::{PendingId, RecordId, TokenId, VersionId};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{
    Author, CallContext, Category, NewRecord, ProjectArg, Reference, Tag, VersionPatch,
};
use dedoduro_core::pending::{Action, Approver, PendingState};
use dedoduro_core::store::{
    Definition, HistoryEntry, LinkChange, ListQuery, SetChange, Store, StoreConfig, Written,
};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::{Value, json};
use support::TestDb;
use time::macros::datetime;

const TOKEN: &str = concat!("ghp_", "aB3aB3aB3aB3aB3aB3aB3aB3aB3aB3aB3aB3");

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
        cwd: Some("~/Workspace/dedoduro".to_string()),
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

fn tag(text: &str) -> Tag {
    text.parse().unwrap()
}

fn reference(kind: &str, value: &str) -> Reference {
    Reference {
        kind: kind.to_string(),
        value: value.to_string(),
        extra: None,
    }
}

async fn add(store: &Store, value: Value) -> Written {
    store.add(&ctx(), record(value)).await.unwrap()
}

async fn project(store: &Store, name: &str) -> RecordId {
    add(
        store,
        json!({"kind": "project", "project": "none", "title": name}),
    )
    .await
    .id
}

async fn count(db: &TestDb, sql: &str) -> i64 {
    db.connection()
        .query_one_raw(Statement::from_string(DbBackend::Postgres, sql))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index::<i64>(0)
        .unwrap()
}

async fn category_of(db: &TestDb, id: RecordId) -> Option<String> {
    db.connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!("SELECT category::text FROM record_current WHERE record_id = '{id}'"),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index::<Option<String>>(0)
        .unwrap()
}

fn versions(history: &[HistoryEntry]) -> Vec<VersionId> {
    history
        .iter()
        .filter_map(|entry| match entry {
            HistoryEntry::Version { id, .. } => Some(*id),
            HistoryEntry::Event { .. } => None,
        })
        .collect()
}

fn events(history: &[HistoryEntry]) -> Vec<(String, Option<Value>)> {
    history
        .iter()
        .filter_map(|entry| match entry {
            HistoryEntry::Event { action, detail, .. } => Some((action.clone(), detail.clone())),
            HistoryEntry::Version { .. } => None,
        })
        .collect()
}

#[tokio::test]
async fn add_then_get_returns_current_version_with_author() {
    let Some((_db, store)) = setup().await else {
        return;
    };

    let written = add(
        &store,
        json!({
            "kind": "note",
            "project": "none",
            "title": "Estornos",
            "body": "Estornos go as zero-value updates.",
            "tags": ["context:work"],
            "refs": [{"kind": "sei", "value": "25208650"}]
        }),
    )
    .await;
    let view = store.get(written.id).await.unwrap();

    assert_eq!(view.id, written.id);
    assert_eq!(view.kind, "note");
    assert_eq!(view.project, None);
    assert_eq!(view.author, ctx().author);
    assert_eq!(view.version.id, written.version);
    assert_eq!(view.version.author, view.author);
    assert_eq!(view.version.title.as_deref(), Some("Estornos"));
    assert_eq!(view.version.body, "Estornos go as zero-value updates.");
    assert_eq!(view.version.status, None);
    assert_eq!(view.tags, vec![tag("context:work")]);
    assert_eq!(view.refs, vec![reference("sei", "25208650")]);
    assert!(!view.pinned);
    assert!(!view.frozen);
    assert!(written.redacted.is_empty());
}

#[tokio::test]
async fn edit_adds_version_and_history_lists_both() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let first = add(
        &store,
        json!({"kind": "note", "project": "none", "title": "Deploy", "body": "v1"}),
    )
    .await;

    let second = store
        .edit(
            &ctx(),
            first.id,
            first.version,
            patch(json!({"body": "v2"})),
        )
        .await
        .unwrap();
    let unchanged = store
        .edit(
            &ctx(),
            first.id,
            second.version,
            patch(json!({"body": "v2"})),
        )
        .await
        .unwrap();

    assert_ne!(second.version, first.version);
    assert_eq!(unchanged.version, second.version);
    let view = store.get(first.id).await.unwrap();
    assert_eq!(view.version.id, second.version);
    assert_eq!(view.version.body, "v2");
    assert_eq!(view.version.title.as_deref(), Some("Deploy"));
    let old = store.get_version(first.id, first.version).await.unwrap();
    assert_eq!(old.version.body, "v1");
    let history = store.history(first.id).await.unwrap();
    assert_eq!(versions(&history), vec![first.version, second.version]);
}

#[tokio::test]
async fn stale_base_version_is_refused_with_current() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let original = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "original"}),
    )
    .await;

    let first = store
        .edit(
            &ctx(),
            original.id,
            original.version,
            patch(json!({"body": "first session"})),
        )
        .await
        .unwrap();
    let second = store
        .edit(
            &ctx(),
            original.id,
            original.version,
            patch(json!({"body": "second session"})),
        )
        .await
        .unwrap_err();

    assert!(
        matches!(second, CoreError::StaleVersion { current } if current == first.version),
        "{second:?}"
    );
    let history = store.history(original.id).await.unwrap();
    assert_eq!(versions(&history), vec![original.version, first.version]);
    assert_eq!(
        store.get(original.id).await.unwrap().version.body,
        "first session"
    );

    for round in 0..10 {
        let raced = add(
            &store,
            json!({"kind": "note", "project": "none", "body": format!("race {round}")}),
        )
        .await;
        let context = ctx();
        let (left, right) = tokio::join!(
            store.edit(
                &context,
                raced.id,
                raced.version,
                patch(json!({"body": "left"}))
            ),
            store.edit(
                &context,
                raced.id,
                raced.version,
                patch(json!({"body": "right"}))
            ),
        );
        let (winner, loser) = match (left, right) {
            (Ok(winner), Err(loser)) | (Err(loser), Ok(winner)) => (winner, loser),
            (left, right) => panic!("round {round}: {left:?} and {right:?}"),
        };
        assert!(
            matches!(loser, CoreError::StaleVersion { current } if current == winner.version),
            "round {round}: {loser:?}"
        );
        let history = store.history(raced.id).await.unwrap();
        assert_eq!(versions(&history), vec![raced.version, winner.version]);
    }
}

#[tokio::test]
async fn frozen_record_refuses_edit_tags_and_refs_but_takes_pin_comment_and_link() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let evidence_project = project(&store, "transferegov").await;
    let evidence = add(
        &store,
        json!({"kind": "note", "project": evidence_project.to_string(), "body": "evidence"}),
    )
    .await;
    let other = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "other"}),
    )
    .await;
    store
        .set(&ctx(), evidence.id, vec![SetChange::Freeze])
        .await
        .unwrap();

    let edit = store
        .edit(
            &ctx(),
            evidence.id,
            evidence.version,
            patch(json!({"body": "changed"})),
        )
        .await
        .unwrap_err();
    let tags = store
        .set(
            &ctx(),
            evidence.id,
            vec![SetChange::Tags {
                add: vec![tag("sent:yes")],
                remove: Vec::new(),
            }],
        )
        .await
        .unwrap_err();
    let refs = store
        .set(
            &ctx(),
            evidence.id,
            vec![SetChange::Refs {
                add: vec![reference("sei", "1")],
                remove: Vec::new(),
            }],
        )
        .await
        .unwrap_err();
    store
        .set(&ctx(), evidence.id, vec![SetChange::Pin(true)])
        .await
        .unwrap();
    let comment = add(
        &store,
        json!({
            "kind": "comment",
            "body": "sent in SEI process X",
            "links": [{"kind": "comments_on", "to": evidence.id.to_string()}]
        }),
    )
    .await;
    store
        .link(
            &ctx(),
            LinkChange::Add {
                from: other.id,
                to: evidence.id,
                kind: "relates_to".to_string(),
            },
        )
        .await
        .unwrap();

    assert!(matches!(edit, CoreError::Frozen(id) if id == evidence.id));
    assert!(matches!(tags, CoreError::Frozen(id) if id == evidence.id));
    assert!(matches!(refs, CoreError::Frozen(id) if id == evidence.id));
    let view = store.get(evidence.id).await.unwrap();
    assert!(view.frozen);
    assert!(view.pinned);
    assert!(view.tags.is_empty());
    assert!(view.refs.is_empty());
    assert_eq!(view.version.id, evidence.version);
    assert_eq!(view.comments.len(), 1);
    assert_eq!(view.comments[0].id, comment.id);
    assert_eq!(view.comments[0].body, "sent in SEI process X");
    assert_eq!(view.links_in.len(), 1);
    assert_eq!(view.links_in[0].record, other.id);
    assert_eq!(view.links_in[0].kind, "relates_to");
    let comment_view = store.get(comment.id).await.unwrap();
    assert_eq!(comment_view.project, Some(evidence_project));
    assert_eq!(comment_view.links_out[0].record, evidence.id);
    let history = store.history(evidence.id).await.unwrap();
    let actions: Vec<String> = events(&history)
        .into_iter()
        .map(|(action, _)| action)
        .collect();
    assert_eq!(actions, vec!["freeze", "pin"]);
}

async fn comment(store: &Store, on: RecordId, body: &str) -> RecordId {
    add(
        store,
        json!({"kind": "comment", "body": body, "links": [{"kind": "comments_on", "to": on.to_string()}]}),
    )
    .await
    .id
}

#[tokio::test]
async fn set_project_moves_record_and_event_keeps_origin() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let origin = project(&store, "origin").await;
    let target = project(&store, "target").await;
    let note = add(
        &store,
        json!({"kind": "note", "project": origin.to_string(), "body": "moves"}),
    )
    .await;
    let comment = comment(&store, note.id, "a comment").await;
    let reply = self::comment(&store, comment, "a reply").await;
    let stays = add(
        &store,
        json!({"kind": "note", "project": origin.to_string(), "body": "stays"}),
    )
    .await;
    let unrelated = self::comment(&store, stays.id, "stays too").await;

    store
        .set(
            &ctx(),
            note.id,
            vec![SetChange::Project(ProjectArg::Id(target))],
        )
        .await
        .unwrap();
    let refused = store
        .set(
            &ctx(),
            comment,
            vec![SetChange::Project(ProjectArg::Id(origin))],
        )
        .await
        .unwrap_err();

    let view = store.get(note.id).await.unwrap();
    assert_eq!(view.project, Some(target));
    assert_eq!(view.version.id, note.version);
    let moved_event = vec![(
        "project".to_string(),
        Some(json!({"old": origin.to_string()})),
    )];
    for id in [note.id, comment, reply] {
        assert_eq!(store.get(id).await.unwrap().project, Some(target));
        assert_eq!(events(&store.history(id).await.unwrap()), moved_event);
    }
    assert_eq!(store.get(unrelated).await.unwrap().project, Some(origin));
    assert!(
        matches!(refused, CoreError::InvalidArgument(_)),
        "{refused:?}"
    );
    let in_target = |kind: Option<&str>| ListQuery {
        project: ProjectArg::Id(target),
        kind: kind.map(str::to_string),
        ..ListQuery::default()
    };
    let listed = store.list(&ctx(), in_target(None)).await.unwrap();
    let comments = store
        .list(&ctx(), in_target(Some("comment")))
        .await
        .unwrap();
    assert_eq!(
        listed.items.iter().map(|item| item.id).collect::<Vec<_>>(),
        vec![note.id]
    );
    assert_eq!(
        comments
            .items
            .iter()
            .map(|item| item.id)
            .collect::<Vec<_>>(),
        vec![reply, comment]
    );
}

#[tokio::test]
async fn comment_on_a_project_belongs_to_that_project() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let dedoduro = project(&store, "dedoduro").await;

    let comment = comment(&store, dedoduro, "v2 deploy went fine").await;

    assert_eq!(store.get(comment).await.unwrap().project, Some(dedoduro));
    let view = store.get(dedoduro).await.unwrap();
    assert_eq!(view.project, None);
    assert_eq!(view.comments[0].id, comment);
}

#[tokio::test]
async fn personal_diary_lists_no_projects() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let projects = [
        project(&store, "dedoduro").await,
        project(&store, "other").await,
    ];
    let note = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "diary"}),
    )
    .await;
    let diary = |kind: Option<&str>, path: Option<&str>| ListQuery {
        project: ProjectArg::None,
        kind: kind.map(str::to_string),
        path: path.map(str::to_string),
        ..ListQuery::default()
    };

    let listed = store.list(&ctx(), diary(None, None)).await.unwrap();
    let root = store.list(&ctx(), diary(None, Some("/"))).await.unwrap();
    let listed_projects = store
        .list(&ctx(), diary(Some("project"), None))
        .await
        .unwrap();

    let ids = |page: &dedoduro_core::store::ListPage| {
        page.items.iter().map(|item| item.id).collect::<Vec<_>>()
    };
    assert_eq!(ids(&listed), vec![note.id]);
    assert_eq!(ids(&root), vec![note.id]);
    assert_eq!(ids(&listed_projects), vec![projects[1], projects[0]]);
}

#[tokio::test]
async fn name_is_unique_per_project_and_folder() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let dedoduro = project(&store, "dedoduro").await;
    add(
        &store,
        json!({"kind": "document", "project": dedoduro.to_string(), "path": "plans", "name": "a.md", "body": "# A"}),
    )
    .await;

    let taken = store
        .add(
            &ctx(),
            record(
                json!({"kind": "document", "project": dedoduro.to_string(), "path": "/plans/", "name": "a.md", "body": "# B"}),
            ),
        )
        .await
        .unwrap_err();

    assert!(
        matches!(&taken, CoreError::NameTaken { path, name } if path == "plans/" && name == "a.md"),
        "{taken:?}"
    );
}

#[tokio::test]
async fn same_name_in_other_folder_is_fine() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let dedoduro = project(&store, "dedoduro").await;
    let other = project(&store, "other").await;

    for (project, path) in [(dedoduro, "plans"), (dedoduro, "specs"), (other, "plans")] {
        add(
            &store,
            json!({"kind": "document", "project": project.to_string(), "path": path, "name": "a.md", "body": "# A"}),
        )
        .await;
    }
    let moved = add(
        &store,
        json!({"kind": "document", "project": dedoduro.to_string(), "path": "drafts", "name": "a.md", "body": "# A"}),
    )
    .await;
    let renamed = store
        .edit(
            &ctx(),
            moved.id,
            moved.version,
            patch(json!({"path": "plans"})),
        )
        .await
        .unwrap_err();

    assert!(
        matches!(renamed, CoreError::NameTaken { .. }),
        "{renamed:?}"
    );
}

#[tokio::test]
async fn unknown_status_lists_allowed() {
    let Some((db, store)) = setup().await else {
        return;
    };

    let refused = store
        .add(
            &ctx(),
            record(json!({"kind": "task", "project": "none", "title": "t", "status": "sovled"})),
        )
        .await
        .unwrap_err();
    let defaulted = add(
        &store,
        json!({"kind": "task", "project": "none", "title": "t"}),
    )
    .await;

    assert!(
        matches!(&refused, CoreError::UnknownStatus { kind, status, allowed }
            if kind == "task" && status == "sovled" && allowed == &["todo", "doing", "blocked", "done", "dropped"]),
        "{refused:?}"
    );
    let view = store.get(defaulted.id).await.unwrap();
    assert_eq!(view.version.status.as_deref(), Some("todo"));
    assert_eq!(
        category_of(&db, defaulted.id).await.as_deref(),
        Some("open")
    );
}

#[tokio::test]
async fn project_status_extends_kind_statuses() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let board = project(&store, "board").await;
    let plain = project(&store, "plain").await;

    let changed = store
        .define(
            &ctx(),
            Definition::Status {
                kind: "task".to_string(),
                project: Some(board),
                name: "in-review".to_string(),
                category: Category::Active,
            },
        )
        .await
        .unwrap();
    let reviewed = add(
        &store,
        json!({"kind": "task", "project": board.to_string(), "title": "t", "status": "in-review"}),
    )
    .await;
    let refused = store
        .add(
            &ctx(),
            record(
                json!({"kind": "task", "project": plain.to_string(), "title": "t", "status": "in-review"}),
            ),
        )
        .await
        .unwrap_err();
    let wrong = store
        .add(
            &ctx(),
            record(
                json!({"kind": "task", "project": board.to_string(), "title": "t", "status": "sovled"}),
            ),
        )
        .await
        .unwrap_err();

    assert!(!changed.kinds_changed);
    assert_eq!(
        category_of(&db, reviewed.id).await.as_deref(),
        Some("active")
    );
    assert!(
        matches!(&refused, CoreError::UnknownStatus { allowed, .. } if !allowed.contains(&"in-review".to_string())),
        "{refused:?}"
    );
    assert!(
        matches!(&wrong, CoreError::UnknownStatus { allowed, .. }
            if allowed == &["todo", "doing", "blocked", "done", "dropped", "in-review"]),
        "{wrong:?}"
    );
}

#[tokio::test]
async fn link_direction_is_enforced() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let note = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "n"}),
    )
    .await;
    let error = add(
        &store,
        json!({"kind": "error", "project": "none", "data": {"message": "linker 'cc' not found"}}),
    )
    .await;
    let solution = add(
        &store,
        json!({"kind": "solution", "project": "none", "title": "install base-devel"}),
    )
    .await;

    let refused = store
        .link(
            &ctx(),
            LinkChange::Add {
                from: note.id,
                to: error.id,
                kind: "solves".to_string(),
            },
        )
        .await
        .unwrap_err();
    store
        .link(
            &ctx(),
            LinkChange::Add {
                from: solution.id,
                to: error.id,
                kind: "solves".to_string(),
            },
        )
        .await
        .unwrap();

    assert!(
        matches!(&refused, CoreError::LinkDirection { kind, from, to }
            if kind == "solves" && from == "note" && to == "error"),
        "{refused:?}"
    );
    let view = store.get(error.id).await.unwrap();
    assert_eq!(view.links_in.len(), 1);
    assert_eq!(view.links_in[0].record, solution.id);
    assert_eq!(view.links_in[0].kind, "solves");
}

#[tokio::test]
async fn unknown_link_kind_is_refused() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let solution = add(
        &store,
        json!({"kind": "solution", "project": "none", "title": "s"}),
    )
    .await;
    let error = add(
        &store,
        json!({"kind": "error", "project": "none", "data": {"message": "boom"}}),
    )
    .await;

    let refused = store
        .link(
            &ctx(),
            LinkChange::Add {
                from: solution.id,
                to: error.id,
                kind: "sovles".to_string(),
            },
        )
        .await
        .unwrap_err();

    assert!(matches!(&refused, CoreError::UnknownLinkKind(kind) if kind == "sovles"));
    assert!(store.get(error.id).await.unwrap().links_in.is_empty());
}

#[tokio::test]
async fn removed_link_leaves_event() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let from = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "a"}),
    )
    .await;
    let to = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "b"}),
    )
    .await;
    let context = ctx();
    let link = |change| store.link(&context, change);
    link(LinkChange::Add {
        from: from.id,
        to: to.id,
        kind: "relates_to".to_string(),
    })
    .await
    .unwrap();

    link(LinkChange::Remove {
        from: from.id,
        to: to.id,
        kind: "relates_to".to_string(),
    })
    .await
    .unwrap();

    assert!(store.get(from.id).await.unwrap().links_out.is_empty());
    let history = store.history(from.id).await.unwrap();
    let removed = events(&history);
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].0, "unlink");
    let old = removed[0].1.as_ref().unwrap()["old"].clone();
    assert_eq!(old["kind"], "relates_to");
    assert_eq!(old["to"], to.id.to_string());
    assert_eq!(old["author"]["label"], "laptop");
}

async fn documents(store: &Store, project: RecordId, places: &[(&str, &str)]) -> Vec<Written> {
    let mut written = Vec::new();
    for (path, name) in places {
        written.push(
            add(
                store,
                json!({"kind": "document", "project": project.to_string(), "path": path, "name": name, "body": format!("# {name}")}),
            )
            .await,
        );
    }
    written
}

#[tokio::test]
async fn move_folder_versions_each_record() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let dedoduro = project(&store, "dedoduro").await;
    let written = documents(
        &store,
        dedoduro,
        &[("plans", "a.md"), ("plans/old", "b.md"), ("plansx", "c.md")],
    )
    .await;

    let moved = store
        .move_folder(&ctx(), Some(dedoduro), "plans", "archive/plans")
        .await
        .unwrap();

    assert_eq!(moved, 2);
    let mut paths = Vec::new();
    for document in &written {
        let view = store.get(document.id).await.unwrap();
        paths.push(view.version.path.clone());
        let expected = if view.version.path.as_deref() == Some("plansx/") {
            1
        } else {
            2
        };
        assert_eq!(
            versions(&store.history(document.id).await.unwrap()).len(),
            expected
        );
    }
    assert_eq!(
        paths,
        vec![
            Some("archive/plans/".to_string()),
            Some("archive/plans/old/".to_string()),
            Some("plansx/".to_string())
        ]
    );
}

#[tokio::test]
async fn move_folder_with_frozen_record_changes_nothing() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let dedoduro = project(&store, "dedoduro").await;
    let written = documents(
        &store,
        dedoduro,
        &[("plans", "a.md"), ("plans/old", "b.md")],
    )
    .await;
    store
        .set(&ctx(), written[1].id, vec![SetChange::Freeze])
        .await
        .unwrap();

    let refused = store
        .move_folder(&ctx(), Some(dedoduro), "plans/", "archive/")
        .await
        .unwrap_err();

    assert!(
        matches!(&refused, CoreError::FrozenInFolder(ids) if ids == &vec![written[1].id]),
        "{refused:?}"
    );
    for (document, path) in written.iter().zip(["plans/", "plans/old/"]) {
        let view = store.get(document.id).await.unwrap();
        assert_eq!(view.version.path.as_deref(), Some(path));
        assert_eq!(view.version.id, document.version);
    }
}

#[tokio::test]
async fn stored_text_is_redacted_everywhere() {
    let Some((db, store)) = setup().await else {
        return;
    };

    let written = add(
        &store,
        json!({
            "kind": "error",
            "project": "none",
            "title": format!("push failed with {TOKEN}"),
            "body": format!("GITHUB_TOKEN={TOKEN} git push"),
            "data": {"message": format!("bad credentials {TOKEN}"), "cause": "expired"},
            "tags": [format!("ticket:{TOKEN}")],
            "refs": [{"kind": "token", "value": TOKEN}]
        }),
    )
    .await;

    assert_eq!(written.redacted, vec!["github-pat"]);
    let leaks = count(
        &db,
        "SELECT (SELECT count(*) FROM record_versions WHERE concat_ws(' ', path, name, title, type, body, data::text) LIKE '%ghp_%')
              + (SELECT count(*) FROM record_current WHERE concat_ws(' ', path, name, title, type, search_text, trgm_text) LIKE '%ghp_%')
              + (SELECT count(*) FROM record_refs WHERE concat_ws(' ', kind, value, extra::text) LIKE '%ghp_%')
              + (SELECT count(*) FROM record_tags WHERE concat_ws(' ', key, value) LIKE '%ghp_%')",
    )
    .await;
    assert_eq!(leaks, 0);
    let view = store.get(written.id).await.unwrap();
    assert_eq!(view.tags, vec![tag("ticket:[REDACTED:github-pat]")]);
    assert_eq!(
        view.version.title.as_deref(),
        Some("push failed with [REDACTED:github-pat]")
    );
    assert_eq!(
        view.version.data["message"],
        "bad credentials [REDACTED:github-pat]"
    );
    assert_eq!(view.refs, vec![reference("token", "[REDACTED:github-pat]")]);
    let searchable = count(
        &db,
        "SELECT count(*) FROM record_current WHERE search_text LIKE '%bad credentials [REDACTED:github-pat]%expired%'",
    )
    .await;
    assert_eq!(searchable, 1);
}

#[tokio::test]
async fn define_redacts_what_it_stores_and_refuses_secret_names() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let secret_name = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");

    let kind = store
        .define(
            &ctx(),
            Definition::Kind {
                name: "runbook".to_string(),
                summary: format!("steps to run; deploy key {TOKEN}"),
                schema: json!({
                    "type": "object",
                    "properties": {"host": {"type": "string", "description": format!("default {TOKEN}")}}
                }),
            },
        )
        .await
        .unwrap();
    let rule = store
        .define(
            &ctx(),
            Definition::TypeRule {
                project: None,
                pattern: format!("vault/{TOKEN}/**"),
                r#type: format!("key {TOKEN}"),
            },
        )
        .await
        .unwrap();
    let refused = [
        Definition::Kind {
            name: secret_name.to_string(),
            summary: "a kind".to_string(),
            schema: json!({"type": "object"}),
        },
        Definition::Status {
            kind: "task".to_string(),
            project: None,
            name: secret_name.to_string(),
            category: Category::Active,
        },
        Definition::LinkKind {
            name: secret_name.to_string(),
            from_kinds: None,
            to_kinds: None,
        },
    ];
    let mut answers = Vec::new();
    for definition in refused {
        answers.push(store.define(&ctx(), definition).await);
    }

    assert!(kind.kinds_changed);
    assert_eq!(kind.redacted, vec!["github-pat"]);
    assert!(!rule.kinds_changed);
    assert_eq!(rule.redacted, vec!["github-pat"]);
    for answer in answers {
        let Err(CoreError::InvalidArgument(message)) = answer else {
            panic!("expected InvalidArgument, got {answer:?}");
        };
        assert!(message.contains("github-pat"), "{message}");
        assert!(!message.contains("ghp_"), "{message}");
    }
    let leaks = count(
        &db,
        "SELECT (SELECT count(*) FROM kinds WHERE concat_ws(' ', name, summary, schema::text) LIKE '%ghp_%')
              + (SELECT count(*) FROM statuses WHERE name LIKE '%ghp_%')
              + (SELECT count(*) FROM link_kinds WHERE name LIKE '%ghp_%')
              + (SELECT count(*) FROM type_rules WHERE concat_ws(' ', pattern, type) LIKE '%ghp_%')",
    )
    .await;
    assert_eq!(leaks, 0);
    let summary = count(
        &db,
        "SELECT count(*) FROM kinds WHERE name = 'runbook' AND summary = 'steps to run; deploy key [REDACTED:github-pat]'",
    )
    .await;
    assert_eq!(summary, 1);
}

#[tokio::test]
async fn type_comes_from_argument_then_front_matter_then_rules() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let dedoduro = project(&store, "dedoduro").await;
    for (project, pattern, kind) in [
        (None, "docs/**", "reference"),
        (Some(dedoduro), "docs/superpowers/plans/**", "plan"),
        (None, "*.md", "markdown"),
    ] {
        store
            .define(
                &ctx(),
                Definition::TypeRule {
                    project,
                    pattern: pattern.to_string(),
                    r#type: kind.to_string(),
                },
            )
            .await
            .unwrap();
    }
    let front_matter = "---\ntitle: x\ntype: decision\n---\n# Plan\n";
    let cases = [
        (
            json!({"path": "docs/superpowers/plans", "name": "a.md", "type": "spec", "body": front_matter}),
            Some("spec"),
        ),
        (
            json!({"path": "docs/superpowers/plans", "name": "b.md", "body": front_matter}),
            Some("decision"),
        ),
        (
            json!({"path": "docs/superpowers/plans", "name": "c.md", "body": "# Plan"}),
            Some("plan"),
        ),
        (
            json!({"path": "docs/runbooks", "name": "d.md", "body": "# Runbook"}),
            Some("reference"),
        ),
        (json!({"name": "e.md", "body": "# Root"}), Some("markdown")),
        (
            json!({"path": "misc", "name": "f.md", "body": "# Misc"}),
            None,
        ),
    ];

    for (mut input, expected) in cases {
        input["kind"] = json!("document");
        input["project"] = json!(dedoduro.to_string());
        let written = add(&store, input.clone()).await;
        let view = store.get(written.id).await.unwrap();
        assert_eq!(view.version.type_name.as_deref(), expected, "{input}");
    }
    let titled = store
        .list(
            &ctx(),
            ListQuery {
                project: ProjectArg::Id(dedoduro),
                path: Some("docs/superpowers/plans".to_string()),
                ..ListQuery::default()
            },
        )
        .await
        .unwrap();
    assert!(
        titled
            .items
            .iter()
            .all(|item| item.title.as_deref() == Some("Plan"))
    );
}

#[tokio::test]
async fn ls_lists_subfolders_with_counts_then_records() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let dedoduro = project(&store, "dedoduro").await;
    let place = dedoduro.to_string();
    documents(
        &store,
        dedoduro,
        &[("plans", "a.md"), ("plans/old", "b.md"), ("specs", "c.md")],
    )
    .await;
    add(
        &store,
        json!({"kind": "folder", "project": place, "path": "tests/load"}),
    )
    .await;
    let root_note = add(
        &store,
        json!({"kind": "note", "project": place, "body": "first line\nsecond"}),
    )
    .await;
    add(
        &store,
        json!({"kind": "log", "project": place, "body": "deployed"}),
    )
    .await;
    add(
        &store,
        json!({"kind": "comment", "body": "c", "links": [{"kind": "comments_on", "to": root_note.id.to_string()}]}),
    )
    .await;
    let context = ctx();
    let ls = |path: &str| {
        store.list(
            &context,
            ListQuery {
                project: ProjectArg::Id(dedoduro),
                path: Some(path.to_string()),
                ..ListQuery::default()
            },
        )
    };

    let root = ls("/").await.unwrap();
    let plans = ls("plans").await.unwrap();

    let folders = |page: &dedoduro_core::store::ListPage| {
        page.folders
            .iter()
            .map(|folder| (folder.path.clone(), folder.count))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        folders(&root),
        vec![
            ("plans/".to_string(), 2),
            ("specs/".to_string(), 1),
            ("tests/".to_string(), 0)
        ]
    );
    assert_eq!(
        root.items.iter().map(|item| item.id).collect::<Vec<_>>(),
        vec![root_note.id]
    );
    assert_eq!(root.items[0].title.as_deref(), Some("first line"));
    assert_eq!(folders(&plans), vec![("plans/old/".to_string(), 1)]);
    assert_eq!(
        plans
            .items
            .iter()
            .map(|item| item.name.clone())
            .collect::<Vec<_>>(),
        vec![Some("a.md".to_string())]
    );
}

#[tokio::test]
async fn list_filters_and_pages_with_cursor() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let mut ids = Vec::new();
    for title in ["a", "b", "c"] {
        let written = add(
            &store,
            json!({"kind": "task", "project": "none", "title": title, "tags": ["milestone:v1"]}),
        )
        .await;
        ids.push(written.id);
    }
    add(
        &store,
        json!({"kind": "task", "project": "none", "title": "done", "status": "done", "tags": ["milestone:v1"]}),
    )
    .await;
    add(
        &store,
        json!({"kind": "task", "project": "none", "title": "untagged"}),
    )
    .await;
    let query = |cursor: Option<String>| ListQuery {
        project: ProjectArg::None,
        kind: Some("task".to_string()),
        status: Some(Category::Open),
        tags: vec![tag("milestone:v1")],
        limit: 2,
        cursor,
        ..ListQuery::default()
    };

    let first = store.list(&ctx(), query(None)).await.unwrap();
    let second = store
        .list(&ctx(), query(first.next_cursor.clone()))
        .await
        .unwrap();

    let listed: Vec<RecordId> = first
        .items
        .iter()
        .chain(second.items.iter())
        .map(|item| item.id)
        .collect();
    ids.reverse();
    assert_eq!(listed, ids);
    assert!(first.next_cursor.is_some());
    assert_eq!(second.next_cursor, None);
    assert!(first.folders.is_empty());
}

#[tokio::test]
async fn list_leaves_hook_runs_out_unless_asked() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let place = project(&store, "dedoduro").await;
    let run = |title: &str, path: Option<&str>, data: Value| json!({"kind": "test_run", "project": place.to_string(), "path": path, "title": title, "data": data});
    let hook = json!({"mode": "automated", "recorded_by": "hook"});
    let manual = json!({"mode": "manual"});
    for title in ["first", "second", "third"] {
        add(&store, json!({"kind": "note", "project": place.to_string(), "path": "docs/", "name": title, "title": title})).await;
        add(&store, run(title, None, hook.clone())).await;
        add(&store, run(title, Some("docs/"), hook.clone())).await;
        add(&store, run(title, Some("runs/"), hook.clone())).await;
        add(
            &store,
            json!({"kind": "note", "project": place.to_string(), "title": title}),
        )
        .await;
    }
    add(&store, run("by hand", None, manual)).await;
    let context = ctx();
    let list = |kind: Option<&str>, path: Option<&str>, cursor: Option<String>| {
        store.list(
            &context,
            ListQuery {
                project: ProjectArg::Id(place),
                kind: kind.map(str::to_string),
                path: path.map(str::to_string),
                cursor,
                limit: 3,
                ..ListQuery::default()
            },
        )
    };
    let shown = |page: &dedoduro_core::store::ListPage| {
        page.items
            .iter()
            .map(|item| format!("{} {}", item.kind, item.title.clone().unwrap_or_default()))
            .collect::<Vec<_>>()
    };
    let folders = |page: &dedoduro_core::store::ListPage| {
        page.folders
            .iter()
            .map(|folder| (folder.path.clone(), folder.count))
            .collect::<Vec<_>>()
    };

    let root = list(None, Some(""), None).await.unwrap();
    let rest = list(None, Some(""), root.next_cursor.clone())
        .await
        .unwrap();
    let docs = list(None, Some("docs/"), None).await.unwrap();
    let everywhere = list(None, None, None).await.unwrap();
    let asked = list(Some("test_run"), Some(""), None).await.unwrap();

    assert_eq!(
        shown(&root),
        ["test_run by hand", "note third", "note second"]
    );
    assert_eq!(folders(&root), [("docs/".to_string(), 3)]);
    assert_eq!(shown(&rest), ["note first"]);
    assert_eq!(rest.next_cursor, None);
    assert_eq!(shown(&docs), ["note third", "note second", "note first"]);
    assert_eq!(docs.next_cursor, None);
    assert_eq!(
        shown(&everywhere),
        ["test_run by hand", "note third", "note third"]
    );
    assert_eq!(
        shown(&asked),
        ["test_run by hand", "test_run third", "test_run second"]
    );
    assert_eq!(
        folders(&asked),
        [("docs/".to_string(), 6), ("runs/".to_string(), 3)]
    );
}

#[tokio::test]
async fn define_kind_then_add_validates_against_schema() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let schema = json!({
        "type": "object",
        "required": ["choice"],
        "properties": {"choice": {"type": "string"}},
        "additionalProperties": false
    });
    let decision = |data: Value| {
        record(json!({"kind": "decision", "project": "none", "title": "db", "data": data}))
    };

    let unknown = store
        .add(&ctx(), decision(json!({"choice": "postgres"})))
        .await
        .unwrap_err();
    let definition = || Definition::Kind {
        name: "decision".to_string(),
        summary: "A decision and what was chosen".to_string(),
        schema: schema.clone(),
    };
    let created = store.define(&ctx(), definition()).await.unwrap();
    let repeated = store.define(&ctx(), definition()).await.unwrap();
    let invalid = store
        .add(&ctx(), decision(json!({"choice": 3})))
        .await
        .unwrap_err();
    let valid = store
        .add(&ctx(), decision(json!({"choice": "postgres"})))
        .await
        .unwrap();

    assert!(matches!(&unknown, CoreError::UnknownKind(kind) if kind == "decision"));
    assert!(created.kinds_changed);
    assert!(!repeated.kinds_changed);
    assert!(
        matches!(&invalid, CoreError::InvalidData(data) if data.fields.contains("choice")),
        "{invalid:?}"
    );
    assert_eq!(
        store.get(valid.id).await.unwrap().version.data,
        json!({"choice": "postgres"})
    );
}

async fn register_token(db: &TestDb) {
    db.connection()
        .execute_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "INSERT INTO tokens (id, label, hash, created_at) VALUES ('{}', 'laptop', '\\x00', now())",
                ctx().author.token
            ),
        ))
        .await
        .unwrap();
}

async fn raw_record(db: &TestDb, kind: &str, project: Option<RecordId>) -> RecordId {
    let id = RecordId::new();
    let project = project.map_or("NULL".to_string(), |project| format!("'{project}'"));
    db.connection()
        .execute_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "INSERT INTO records (id, kind, project, created_at, author) VALUES ('{id}', '{kind}', {project}, now(), '{{}}')"
            ),
        ))
        .await
        .unwrap();
    id
}

async fn raw_link(db: &TestDb, from: RecordId, to: RecordId, kind: &str) {
    db.connection()
        .execute_raw(Statement::from_string(
            DbBackend::Postgres,
            format!(
                "INSERT INTO links (id, from_id, to_id, kind, author, created_at) VALUES ('{}', '{from}', '{to}', '{kind}', '{{}}', now())",
                RecordId::new()
            ),
        ))
        .await
        .unwrap();
}

async fn exists(db: &TestDb, id: RecordId) -> bool {
    count(
        db,
        &format!("SELECT count(*) FROM records WHERE id = '{id}'"),
    )
    .await
        == 1
}

async fn relate(store: &Store, from: RecordId, to: RecordId) {
    store
        .link(
            &ctx(),
            LinkChange::Add {
                from,
                to,
                kind: "relates_to".to_string(),
            },
        )
        .await
        .unwrap();
}

struct Evidence {
    note: RecordId,
    comment: RecordId,
    reply: RecordId,
    reminder: RecordId,
    own_file: RecordId,
    shared_file: RecordId,
    other: RecordId,
}

async fn evidence(db: &TestDb, store: &Store) -> Evidence {
    let note = add(
        store,
        json!({"kind": "note", "project": "none", "body": "evidence"}),
    )
    .await;
    store
        .edit(
            &ctx(),
            note.id,
            note.version,
            patch(json!({"body": "evidence\nsent"})),
        )
        .await
        .unwrap();
    let other = add(
        store,
        json!({"kind": "note", "project": "none", "body": "other"}),
    )
    .await
    .id;
    let first = comment(store, note.id, "sent in SEI").await;
    let reply = comment(store, first, "confirmed").await;
    let reminder = raw_record(db, "reminder", None).await;
    raw_link(db, reminder, note.id, "reminds_about").await;
    let own_file = raw_record(db, "file", None).await;
    raw_link(db, own_file, note.id, "attached_to").await;
    let shared_file = raw_record(db, "file", None).await;
    raw_link(db, shared_file, note.id, "attached_to").await;
    raw_link(db, shared_file, other, "attached_to").await;
    for id in [note.id, first] {
        store
            .set(&ctx(), id, vec![SetChange::Freeze])
            .await
            .unwrap();
    }
    Evidence {
        note: note.id,
        comment: first,
        reply,
        reminder,
        own_file,
        shared_file,
        other,
    }
}

#[tokio::test]
async fn plan_delete_counts_children_and_frozen() {
    let Some((db, store)) = setup().await else {
        return;
    };
    register_token(&db).await;
    let evidence = evidence(&db, &store).await;

    let plan = store.plan_delete(evidence.note).await.unwrap();
    let pending = store
        .request(
            &ctx(),
            Action::Delete {
                record: evidence.note,
            },
        )
        .await
        .unwrap();

    assert_eq!(plan.record, evidence.note);
    assert_eq!(plan.kind, "note");
    assert_eq!(
        plan.counts.into_iter().collect::<Vec<_>>(),
        vec![
            ("comment".to_string(), 2),
            ("file".to_string(), 1),
            ("reminder".to_string(), 1),
        ]
    );
    assert_eq!(plan.versions, 4);
    assert_eq!(plan.events, 2);
    assert_eq!(plan.frozen, 2);
    assert_eq!(
        pending.summary,
        format!(
            "deletes note \"evidence\" ({}): 2 comments, 1 attachment, 1 reminder, 2 of them frozen",
            evidence.note
        )
    );
    assert_eq!(
        pending.expires_at - pending.created_at,
        time::Duration::minutes(10)
    );
    assert!(exists(&db, evidence.note).await);
    assert_eq!(
        store.pending_status(pending.id).await.unwrap(),
        PendingState::Waiting
    );
}

#[tokio::test]
async fn delete_cascades_to_comments_reminders_versions_events() {
    let Some((db, store)) = setup().await else {
        return;
    };
    register_token(&db).await;
    let evidence = evidence(&db, &store).await;
    let gone = [
        evidence.note,
        evidence.comment,
        evidence.reply,
        evidence.reminder,
        evidence.own_file,
    ];
    let pending = store
        .request(
            &ctx(),
            Action::Delete {
                record: evidence.note,
            },
        )
        .await
        .unwrap();

    let outcome = store
        .approve(pending.id, Approver::Container)
        .await
        .unwrap();

    assert_eq!(
        outcome.summary,
        format!(
            "deleted note \"evidence\" ({}): 2 comments, 1 attachment, 1 reminder, 2 of them frozen",
            evidence.note
        )
    );
    let list = gone
        .iter()
        .map(|id| format!("'{id}'"))
        .collect::<Vec<_>>()
        .join(", ");
    for table in [
        "records WHERE id",
        "record_versions WHERE record_id",
        "events WHERE record_id",
        "record_current WHERE record_id",
    ] {
        assert_eq!(
            count(&db, &format!("SELECT count(*) FROM {table} IN ({list})")).await,
            0,
            "{table}"
        );
    }
    assert!(exists(&db, evidence.shared_file).await);
    assert!(exists(&db, evidence.other).await);
    assert_eq!(
        store.pending_status(pending.id).await.unwrap(),
        PendingState::Done(outcome)
    );
}

#[tokio::test]
async fn delete_reopens_errors_it_solved_and_keeps_records_elsewhere() {
    let Some((db, store)) = setup().await else {
        return;
    };
    register_token(&db).await;
    let elsewhere = project(&store, "elsewhere").await;
    let error = add(
        &store,
        json!({"kind": "error", "project": elsewhere.to_string(), "data": {"message": "port 5432 is already allocated"}}),
    )
    .await
    .id;
    let covered = add(
        &store,
        json!({"kind": "error", "project": elsewhere.to_string(), "data": {"message": "disk quota exceeded on /var"}}),
    )
    .await
    .id;
    let solution = add(
        &store,
        json!({"kind": "solution", "project": "none", "title": "stop the old container", "status": "works", "links": [
            {"kind": "solves", "to": error.to_string()},
            {"kind": "solves", "to": covered.to_string()}
        ]}),
    )
    .await
    .id;
    add(
        &store,
        json!({"kind": "solution", "project": "none", "title": "prune old images", "status": "works", "links": [{"kind": "solves", "to": covered.to_string()}]}),
    )
    .await;
    let before = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "points at the solution"}),
    )
    .await
    .id;
    let after = add(
        &store,
        json!({"kind": "note", "project": elsewhere.to_string(), "body": "the solution points here"}),
    )
    .await
    .id;
    relate(&store, before, solution).await;
    relate(&store, solution, after).await;
    assert_eq!(category_of(&db, error).await.as_deref(), Some("done"));
    let pending = store
        .request(&ctx(), Action::Delete { record: solution })
        .await
        .unwrap();

    let outcome = store
        .approve(pending.id, Approver::Container)
        .await
        .unwrap();

    assert_eq!(
        pending.summary,
        format!("deletes solution \"stop the old container\" ({solution}); reopens 1 error")
    );
    assert_eq!(
        outcome.summary,
        format!("deleted solution \"stop the old container\" ({solution}); reopened 1 error")
    );
    assert!(!exists(&db, solution).await);
    for kept in [error, covered, before, after, elsewhere] {
        assert!(exists(&db, kept).await);
    }
    assert_eq!(
        count(
            &db,
            &format!(
                "SELECT count(*) FROM links WHERE from_id = '{solution}' OR to_id = '{solution}'"
            )
        )
        .await,
        0
    );
    assert!(store.get(before).await.unwrap().links_out.is_empty());
    assert!(store.get(after).await.unwrap().links_in.is_empty());
    assert_eq!(category_of(&db, error).await.as_deref(), Some("open"));
    assert_eq!(category_of(&db, covered).await.as_deref(), Some("done"));
}

#[tokio::test]
async fn project_delete_covers_every_record() {
    let Some((db, store)) = setup().await else {
        return;
    };
    register_token(&db).await;
    let board = project(&store, "board").await;
    let neighbour = project(&store, "neighbour").await;
    let first = add(
        &store,
        json!({"kind": "note", "project": board.to_string(), "body": "first"}),
    )
    .await
    .id;
    add(
        &store,
        json!({"kind": "note", "project": board.to_string(), "body": "second"}),
    )
    .await;
    let task = add(
        &store,
        json!({"kind": "task", "project": board.to_string(), "title": "ship"}),
    )
    .await
    .id;
    comment(&store, first, "looks right").await;
    store
        .set(&ctx(), task, vec![SetChange::Freeze])
        .await
        .unwrap();
    let outside = add(
        &store,
        json!({"kind": "note", "project": neighbour.to_string(), "body": "outside"}),
    )
    .await
    .id;
    relate(&store, outside, first).await;
    store
        .link(
            &ctx(),
            LinkChange::Add {
                from: neighbour,
                to: board,
                kind: "uses".to_string(),
            },
        )
        .await
        .unwrap();
    store
        .define(
            &ctx(),
            Definition::Status {
                kind: "task".to_string(),
                project: Some(board),
                name: "in-review".to_string(),
                category: Category::Active,
            },
        )
        .await
        .unwrap();
    store
        .define(
            &ctx(),
            Definition::TypeRule {
                project: Some(board),
                pattern: "plans/**".to_string(),
                r#type: "plan".to_string(),
            },
        )
        .await
        .unwrap();

    let plan = store.plan_delete(board).await.unwrap();
    let pending = store
        .request(&ctx(), Action::Delete { record: board })
        .await
        .unwrap();
    store
        .approve(pending.id, Approver::Container)
        .await
        .unwrap();

    assert_eq!(
        plan.counts.into_iter().collect::<Vec<_>>(),
        vec![
            ("comment".to_string(), 1),
            ("note".to_string(), 2),
            ("task".to_string(), 1),
        ]
    );
    assert_eq!(plan.frozen, 1);
    assert_eq!(
        pending.summary,
        format!(
            "deletes project \"board\" ({board}): 1 comment, 2 notes, 1 task, 1 of them frozen"
        )
    );
    assert_eq!(
        count(
            &db,
            &format!("SELECT count(*) FROM records WHERE id = '{board}' OR project = '{board}'")
        )
        .await,
        0
    );
    for table in ["statuses", "type_rules"] {
        assert_eq!(
            count(
                &db,
                &format!("SELECT count(*) FROM {table} WHERE project = '{board}'")
            )
            .await,
            0
        );
    }
    assert!(exists(&db, neighbour).await);
    assert!(exists(&db, outside).await);
    assert!(store.get(outside).await.unwrap().links_out.is_empty());
    assert!(store.get(neighbour).await.unwrap().links_out.is_empty());
}

#[tokio::test]
async fn approving_twice_runs_the_action_once() {
    let Some((db, store)) = setup().await else {
        return;
    };
    register_token(&db).await;
    let note = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "twice"}),
    )
    .await
    .id;
    let pending = store
        .request(&ctx(), Action::Delete { record: note })
        .await
        .unwrap();

    let (first, second) = tokio::join!(
        store.approve(pending.id, Approver::Container),
        store.approve(pending.id, Approver::Container)
    );
    let third = store
        .approve(pending.id, Approver::Container)
        .await
        .unwrap_err();

    let results = [first, second];
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert!(
        results.iter().any(
            |result| matches!(result, Err(CoreError::PendingDecided(id)) if *id == pending.id)
        )
    );
    assert!(matches!(third, CoreError::PendingDecided(id) if id == pending.id));
    assert!(!exists(&db, note).await);
}

#[tokio::test]
async fn unfreeze_runs_only_when_approved_and_leaves_an_event() {
    let Some((db, store)) = setup().await else {
        return;
    };
    register_token(&db).await;
    let note = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "kept"}),
    )
    .await
    .id;
    store
        .set(&ctx(), note, vec![SetChange::Freeze])
        .await
        .unwrap();

    let pending = store
        .request(&ctx(), Action::Unfreeze { record: note })
        .await
        .unwrap();
    let waiting = store.get(note).await.unwrap().frozen;
    let outcome = store
        .approve(pending.id, Approver::Container)
        .await
        .unwrap();

    assert!(waiting);
    assert_eq!(pending.summary, format!("unfreezes note \"kept\" ({note})"));
    assert_eq!(outcome.summary, format!("unfroze note \"kept\" ({note})"));
    assert!(!store.get(note).await.unwrap().frozen);
    let actions: Vec<(String, Option<Value>)> = events(&store.history(note).await.unwrap());
    assert_eq!(
        actions,
        vec![
            ("freeze".to_string(), Some(json!({"old": false}))),
            ("freeze".to_string(), Some(json!({"old": true}))),
        ]
    );
}

#[tokio::test]
async fn declined_action_is_never_approved() {
    let Some((db, store)) = setup().await else {
        return;
    };
    register_token(&db).await;
    let note = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "declined"}),
    )
    .await
    .id;
    let pending = store
        .request(&ctx(), Action::Delete { record: note })
        .await
        .unwrap();

    store.decline(pending.id).await.unwrap();
    let approved = store
        .approve(pending.id, Approver::Container)
        .await
        .unwrap_err();

    assert!(matches!(approved, CoreError::PendingDecided(id) if id == pending.id));
    assert_eq!(
        store.pending_status(pending.id).await.unwrap(),
        PendingState::Declined
    );
    assert!(exists(&db, note).await);
}

async fn outcome_of(db: &TestDb, id: PendingId) -> Option<String> {
    db.connection()
        .query_one_raw(Statement::from_string(
            DbBackend::Postgres,
            format!("SELECT outcome FROM pending_actions WHERE id = '{id}'"),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index::<Option<String>>(0)
        .unwrap()
}

#[tokio::test]
async fn delete_runs_nothing_when_the_project_gained_a_record() {
    let Some((db, store)) = setup().await else {
        return;
    };
    register_token(&db).await;
    let board = project(&store, "board").await;
    let note = add(
        &store,
        json!({"kind": "note", "project": board.to_string(), "body": "planned"}),
    )
    .await
    .id;
    let pending = store
        .request(&ctx(), Action::Delete { record: board })
        .await
        .unwrap();
    let log = add(
        &store,
        json!({"kind": "log", "project": board.to_string(), "body": "deployed"}),
    )
    .await
    .id;

    let changed = store
        .approve(pending.id, Approver::Container)
        .await
        .unwrap_err();
    let again = store
        .approve(pending.id, Approver::Container)
        .await
        .unwrap_err();

    assert!(matches!(changed, CoreError::PendingChanged(id) if id == pending.id));
    assert!(matches!(again, CoreError::PendingDecided(id) if id == pending.id));
    for kept in [board, note, log] {
        assert!(exists(&db, kept).await);
    }
    assert_eq!(
        outcome_of(&db, pending.id).await.as_deref(),
        Some("changed")
    );
    assert_eq!(
        store.pending_status(pending.id).await.unwrap(),
        PendingState::Changed
    );
}

#[tokio::test]
async fn delete_runs_nothing_when_a_record_was_frozen_after_the_request() {
    let Some((db, store)) = setup().await else {
        return;
    };
    register_token(&db).await;
    let note = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "planned"}),
    )
    .await
    .id;
    let reply = comment(&store, note, "frozen later").await;
    let pending = store
        .request(&ctx(), Action::Delete { record: note })
        .await
        .unwrap();
    store
        .set(&ctx(), reply, vec![SetChange::Freeze])
        .await
        .unwrap();

    let changed = store
        .approve(pending.id, Approver::Container)
        .await
        .unwrap_err();

    assert!(matches!(changed, CoreError::PendingChanged(id) if id == pending.id));
    assert!(exists(&db, note).await);
    assert!(exists(&db, reply).await);
    assert_eq!(
        outcome_of(&db, pending.id).await.as_deref(),
        Some("changed")
    );
}

#[tokio::test]
async fn moving_a_record_needs_a_status_the_target_project_knows() {
    let Some((db, store)) = setup().await else {
        return;
    };
    let board = project(&store, "board").await;
    let plain = project(&store, "plain").await;
    let strict = project(&store, "strict").await;
    for (project, category) in [(board, Category::Active), (strict, Category::Done)] {
        store
            .define(
                &ctx(),
                Definition::Status {
                    kind: "task".to_string(),
                    project: Some(project),
                    name: "in-review".to_string(),
                    category,
                },
            )
            .await
            .unwrap();
    }
    let task = add(
        &store,
        json!({"kind": "task", "project": board.to_string(), "title": "t", "status": "in-review"}),
    )
    .await
    .id;

    let refused = store
        .set(
            &ctx(),
            task,
            vec![SetChange::Project(ProjectArg::Id(plain))],
        )
        .await
        .unwrap_err();
    store
        .set(
            &ctx(),
            task,
            vec![SetChange::Project(ProjectArg::Id(strict))],
        )
        .await
        .unwrap();

    assert!(
        matches!(&refused, CoreError::UnknownStatus { status, allowed, .. }
            if status == "in-review" && allowed == &["todo", "doing", "blocked", "done", "dropped"]),
        "{refused:?}"
    );
    assert_eq!(store.get(task).await.unwrap().project, Some(strict));
    assert_eq!(category_of(&db, task).await.as_deref(), Some("done"));
}

#[tokio::test]
async fn project_needs_a_title() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let alpha = project(&store, "alpha").await;

    let mut refused = Vec::new();
    for value in [
        json!({"kind": "project", "project": "none"}),
        json!({"kind": "project", "project": "none", "title": "  "}),
    ] {
        refused.push(
            store
                .add(&ctx(), record(value))
                .await
                .map(|written| written.id),
        );
    }
    let view = store.get(alpha).await.unwrap();
    let cleared: VersionPatch = serde_json::from_value(json!({"title": null})).unwrap();
    refused.push(
        store
            .edit(&ctx(), alpha, view.version.id, cleared)
            .await
            .map(|written| written.id),
    );

    for answer in refused {
        assert!(
            matches!(&answer, Err(CoreError::InvalidArgument(message)) if message.contains("title")),
            "{answer:?}"
        );
    }
    assert_eq!(
        store.get(alpha).await.unwrap().version.title.as_deref(),
        Some("alpha")
    );
}

#[tokio::test]
async fn a_comment_has_one_target() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let first = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "first"}),
    )
    .await
    .id;
    let second = add(
        &store,
        json!({"kind": "note", "project": "none", "body": "second"}),
    )
    .await
    .id;
    let comment = add(
        &store,
        json!({"kind": "comment", "body": "agreed", "links": [{"kind": "comments_on", "to": first}]}),
    )
    .await
    .id;
    let link = |to: RecordId| LinkChange::Add {
        from: comment,
        to,
        kind: "comments_on".to_string(),
    };

    let again = store.link(&ctx(), link(first)).await;
    let elsewhere = store.link(&ctx(), link(second)).await;
    let twice = store
        .add(
            &ctx(),
            record(json!({
                "kind": "comment", "body": "both",
                "links": [{"kind": "comments_on", "to": first}, {"kind": "comments_on", "to": second}]
            })),
        )
        .await;

    assert!(again.is_ok(), "{again:?}");
    for answer in [elsewhere.map(|()| comment), twice.map(|written| written.id)] {
        assert!(
            matches!(&answer, Err(CoreError::InvalidArgument(message)) if message.contains("one record")),
            "{answer:?}"
        );
    }
    let view = store.get(second).await.unwrap();
    assert!(view.comments.is_empty());
}

async fn started_session(store: &Store) -> RecordId {
    let mut outside = ctx();
    outside.author.session = None;
    let project = store
        .add(
            &outside,
            record(json!({"kind": "project", "project": "none", "title": "alpha"})),
        )
        .await
        .unwrap()
        .id;
    store
        .start_session(&ctx(), "session-1", project)
        .await
        .unwrap();
    project
}

#[tokio::test]
async fn hook_runs_do_not_ask_for_a_handoff() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let project = started_session(&store).await;
    let run = |data: Value| json!({"kind": "test_run", "project": project.to_string(), "title": "nextest", "data": data});

    add(
        &store,
        run(json!({"mode": "automated", "recorded_by": "hook"})),
    )
    .await;
    let after_hook = store.needs_handoff("session-1").await.unwrap();
    add(
        &store,
        json!({"kind": "log", "project": project.to_string(), "body": "moved on"}),
    )
    .await;
    let after_log = store.needs_handoff("session-1").await.unwrap();

    assert!(!after_hook);
    assert!(after_log);
}

#[tokio::test]
async fn a_manual_test_run_asks_for_a_handoff() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let project = started_session(&store).await;
    add(
        &store,
        json!({"kind": "test_run", "project": project.to_string(), "title": "by hand", "data": {"mode": "manual"}}),
    )
    .await;

    assert!(store.needs_handoff("session-1").await.unwrap());
}
