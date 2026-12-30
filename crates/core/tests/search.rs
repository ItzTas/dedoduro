mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dedoduro_core::clock::Clock;
use dedoduro_core::ids::RecordId;
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{
    Author, CallContext, Category, NewRecord, ProjectArg, Tag, VersionPatch,
};
use dedoduro_core::search::{Hit, SearchQuery};
use dedoduro_core::store::{LinkChange, Store, StoreConfig};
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
            token: "01939a4e-0000-7000-8000-000000000001".parse().unwrap(),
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

async fn add(store: &Store, value: Value) -> RecordId {
    store.add(&ctx(), record(value)).await.unwrap().id
}

async fn note(store: &Store, title: &str, body: &str) -> RecordId {
    add(
        store,
        json!({"kind": "note", "project": "none", "title": title, "body": body}),
    )
    .await
}

fn query(text: &str) -> SearchQuery {
    SearchQuery {
        query: text.to_string(),
        ..SearchQuery::default()
    }
}

async fn search(store: &Store, search: SearchQuery) -> Vec<Hit> {
    store.search(&ctx(), search).await.unwrap()
}

fn ids(hits: &[Hit]) -> Vec<RecordId> {
    hits.iter().map(|hit| hit.id).collect()
}

#[tokio::test]
async fn finds_without_accents_and_with_plural() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let wanted = note(
        &store,
        "Lentidão",
        "Os testes de integração do módulo de busca ficaram lentos",
    )
    .await;
    note(&store, "Feira", "Comprar tomate e cebola").await;

    let hits = search(&store, query("teste integracao")).await;

    assert_eq!(ids(&hits), vec![wanted]);
    assert_eq!(hits[0].kind, "note");
    assert_eq!(hits[0].title.as_deref(), Some("Lentidão"));
    assert_eq!(hits[0].link, format!("dedoduro://{wanted}"));
    assert!(!hits[0].via_comment);
    assert!(hits[0].snippet.contains("integração"));
}

#[tokio::test]
async fn finds_english_with_english_stemming() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let wanted = note(
        &store,
        "CI",
        "the test failed on the runner after the upgrade",
    )
    .await;
    note(&store, "Feira", "Comprar tomate e cebola").await;

    let hits = search(&store, query("failing tests")).await;

    assert_eq!(ids(&hits), vec![wanted]);
}

#[tokio::test]
async fn typo_finds_word() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let wanted = note(&store, "Integração contínua", "pipeline").await;
    note(&store, "Feira", "Comprar tomate e cebola").await;

    let hits = search(&store, query("integarção")).await;

    assert_eq!(ids(&hits), vec![wanted]);
}

#[tokio::test]
async fn exact_reference_ranks_first() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let mentioner = note(
        &store,
        "Ofício antigo",
        "processo 25208650 enviado ao setor",
    )
    .await;
    let wanted = add(
        &store,
        json!({
            "kind": "note", "project": "none", "title": "Ofício", "body": "ofício enviado",
            "refs": [{"kind": "sei", "value": "25208650"}]
        }),
    )
    .await;

    let hits = search(&store, query("25208650")).await;

    assert_eq!(ids(&hits), vec![wanted, mentioner]);
}

#[tokio::test]
async fn dropped_ranks_below_current() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let dropped = add(
        &store,
        json!({"kind": "task", "project": "none", "title": "Migrar banco", "status": "dropped"}),
    )
    .await;
    let current = add(
        &store,
        json!({"kind": "task", "project": "none", "title": "Migrar banco", "status": "todo"}),
    )
    .await;

    let hits = search(&store, query("migrar banco")).await;

    assert_eq!(ids(&hits), vec![current, dropped]);
}

#[tokio::test]
async fn comment_match_returns_parent() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let parent = note(&store, "Deploy", "publicado na sexta").await;
    add(
        &store,
        json!({
            "kind": "comment", "body": "pendente aprovação do zebra",
            "links": [{"kind": "comments_on", "to": parent.to_string()}]
        }),
    )
    .await;
    add(
        &store,
        json!({
            "kind": "comment", "body": "sexta de novo",
            "links": [{"kind": "comments_on", "to": parent.to_string()}]
        }),
    )
    .await;

    let by_comment = search(&store, query("zebra")).await;
    let by_both = search(&store, query("sexta")).await;

    assert_eq!(ids(&by_comment), vec![parent]);
    assert!(by_comment[0].via_comment);
    assert!(by_comment[0].snippet.contains("zebra"));
    assert_eq!(ids(&by_both), vec![parent]);
}

#[tokio::test]
async fn error_hit_carries_working_solution() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let error = add(
        &store,
        json!({"kind": "error", "project": "none", "data": {"message": "linker `cc` not found"}}),
    )
    .await;
    let failed = add(
        &store,
        json!({"kind": "solution", "project": "none", "title": "clear the cache", "status": "failed"}),
    )
    .await;
    let working = add(
        &store,
        json!({"kind": "solution", "project": "none", "title": "install base-devel", "status": "works"}),
    )
    .await;
    for solution in [failed, working] {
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

    let hits = search(&store, query("linker")).await;

    assert_eq!(ids(&hits), vec![error]);
    assert_eq!(hits[0].kind, "error");
    assert_eq!(hits[0].status.as_deref(), Some("solved"));
    assert_eq!(
        hits[0].working_solution.as_deref(),
        Some("install base-devel")
    );
}

#[tokio::test]
async fn searches_all_projects_by_default_from_inside_a_project_and_names_project() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    for name in ["alpha", "beta"] {
        add(
            &store,
            json!({
                "kind": "project",
                "project": "none",
                "title": name,
                "refs": [{"kind": "path", "value": format!("~/Workspace/{name}")}]
            }),
        )
        .await;
    }
    let in_alpha = add(
        &store,
        json!({"kind": "note", "project": "alpha", "title": "Gargalo", "body": "gargalo no banco"}),
    )
    .await;
    let in_beta = add(
        &store,
        json!({"kind": "note", "project": "beta", "title": "Gargalo", "body": "gargalo na fila"}),
    )
    .await;
    let personal = note(&store, "Gargalo", "gargalo em casa").await;
    let inside_alpha = CallContext {
        cwd: Some("~/Workspace/alpha/src".to_string()),
        ..ctx()
    };

    let everywhere = store.search(&inside_alpha, query("gargalo")).await.unwrap();
    let only_alpha = search(
        &store,
        SearchQuery {
            project: Some(ProjectArg::Named("alpha".to_string())),
            ..query("gargalo")
        },
    )
    .await;

    let mut found: Vec<(RecordId, Option<String>)> = everywhere
        .iter()
        .map(|hit| (hit.id, hit.project.clone()))
        .collect();
    found.sort();
    let mut expected = vec![
        (in_alpha, Some("alpha".to_string())),
        (in_beta, Some("beta".to_string())),
        (personal, None),
    ];
    expected.sort();
    assert_eq!(found, expected);
    assert_eq!(ids(&only_alpha), vec![in_alpha]);
}

#[tokio::test]
async fn history_flag_finds_old_version_text() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let id = note(&store, "Acesso", "senha antiga xyzzy").await;
    let view = store.get(id).await.unwrap();
    let patch: VersionPatch = serde_json::from_value(json!({"body": "senha nova"})).unwrap();
    store
        .edit(&ctx(), id, view.version.id, patch)
        .await
        .unwrap();

    let current_only = search(&store, query("xyzzy")).await;
    let with_history = search(
        &store,
        SearchQuery {
            history: true,
            ..query("xyzzy")
        },
    )
    .await;

    assert!(current_only.is_empty());
    assert_eq!(ids(&with_history), vec![id]);
}

#[tokio::test]
async fn status_filter_uses_category() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let tasks = [
        ("todo", "Revisar relatório"),
        ("doing", "Revisar relatório"),
        ("done", "Revisar relatório"),
    ];
    let mut by_status = Vec::new();
    for (status, title) in tasks {
        by_status.push(
            add(
                &store,
                json!({"kind": "task", "project": "none", "title": title, "status": status}),
            )
            .await,
        );
    }

    let done = search(
        &store,
        SearchQuery {
            status: Some(Category::Done),
            ..query("revisar relatorio")
        },
    )
    .await;
    let kind_and_tag = search(
        &store,
        SearchQuery {
            kind: Some("note".to_string()),
            tags: vec!["area:x".parse::<Tag>().unwrap()],
            ..query("revisar relatorio")
        },
    )
    .await;

    assert_eq!(ids(&done), vec![by_status[2]]);
    assert!(kind_and_tag.is_empty());
}

#[tokio::test]
async fn limit_cuts_the_merged_list() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    for number in 0..4 {
        note(&store, &format!("Fila {number}"), "problema na fila").await;
    }

    let hits = search(
        &store,
        SearchQuery {
            limit: 2,
            ..query("fila")
        },
    )
    .await;

    assert_eq!(hits.len(), 2);
}

#[tokio::test]
async fn filtered_matches_beyond_the_first_fifty_are_found() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    for number in 0..55 {
        note(&store, &format!("Curta {number}"), "zeta").await;
    }
    let filler = "palavra ".repeat(60);
    let mut wanted = Vec::new();
    for number in 0..5 {
        wanted.push(
            add(
                &store,
                json!({
                    "kind": "task", "project": "none", "title": format!("Longa {number}"),
                    "body": format!("{filler} zeta")
                }),
            )
            .await,
        );
    }

    let hits = search(
        &store,
        SearchQuery {
            kind: Some("task".to_string()),
            ..query("zeta")
        },
    )
    .await;

    let mut found = ids(&hits);
    found.sort();
    wanted.sort();
    assert_eq!(found, wanted);
}

async fn test_run(store: &Store, title: &str, data: Value) -> RecordId {
    add(
        store,
        json!({"kind": "test_run", "project": "none", "title": title, "data": data}),
    )
    .await
}

fn hook_data() -> Value {
    json!({"mode": "automated", "recorded_by": "hook"})
}

#[tokio::test]
async fn search_leaves_hook_runs_out_unless_asked() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let manual = test_run(&store, "quince suite", json!({"mode": "manual"})).await;
    let hooked = test_run(&store, "quince suite", hook_data()).await;
    add(
        &store,
        json!({"kind": "comment", "project": "none", "body": "medlar", "links": [{"kind": "comments_on", "to": hooked.to_string()}]}),
    )
    .await;
    let only_runs = |text: &str| SearchQuery {
        kind: Some("test_run".to_string()),
        ..query(text)
    };

    let default = search(&store, query("quince")).await;
    let asked = search(&store, only_runs("quince")).await;
    let by_comment = search(&store, query("medlar")).await;

    assert_eq!(ids(&default), vec![manual]);
    let mut found = ids(&asked);
    found.sort();
    let mut both = vec![manual, hooked];
    both.sort();
    assert_eq!(found, both);
    assert!(by_comment.is_empty(), "{by_comment:?}");
    assert_eq!(
        ids(&search(&store, only_runs("medlar")).await),
        vec![hooked]
    );
}

#[tokio::test]
async fn sixty_hook_runs_do_not_push_a_note_out_of_the_results() {
    let Some((_db, store)) = setup().await else {
        return;
    };
    let wanted = note(&store, "Feira", "o marmelo quince ficou para depois").await;
    for _ in 0..60 {
        test_run(&store, "quince quince quince", hook_data()).await;
    }

    let hits = search(&store, query("quince")).await;

    assert_eq!(ids(&hits), vec![wanted]);
}
