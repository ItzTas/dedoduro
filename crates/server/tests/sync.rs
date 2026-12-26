use dedodurod_test_support::{Answer, TestServer, json, server};
use serde_json::{Value, json};

const REMOTE: &str = "git@github.com:x/dedoduro.git";
const PLANS: &str = "docs/superpowers/plans/";

async fn post(server: &TestServer, authorization: &str, path: &str, body: Value) -> Answer {
    server.post_json(path, &body, &[authorization]).await
}

async fn diary(server: &TestServer) -> (String, String) {
    let token = server.token("laptop").await;
    let authorization = format!("Authorization: Bearer {}", token.expose());
    let added = post(
        server,
        &authorization,
        "/api/v1/add",
        json!({"kind": "project", "title": "dedoduro", "refs": [{"kind": "git", "value": REMOTE}]}),
    )
    .await;
    assert_eq!(added.status, 200, "{}", added.body);
    let project = json(&added)["id"].as_str().unwrap().to_string();
    (authorization, project)
}

fn present(name: &str, body: &str) -> Value {
    json!({"change": "present", "path": PLANS, "name": name, "body": body})
}

#[tokio::test]
async fn sync_route_round_trip() {
    let Some(server) = server().await else {
        return;
    };
    let (authorization, project) = diary(&server).await;
    let hook = |changes: Value| json!({"changes": changes, "session": "s1", "cwd": "/home/me/dedoduro", "git_remote": REMOTE});

    let large = "x".repeat(1024 * 1024);
    let synced = post(
        &server,
        &authorization,
        "/api/v1/sync",
        hook(json!([
            present("a.md", &large),
            present("b.md", &large),
            present("c.md", &large)
        ])),
    )
    .await;

    assert_eq!(synced.status, 200, "{}", synced.body);
    let synced = json(&synced);
    assert_eq!(synced["project"], json!(project));
    assert_eq!(synced["outcomes"][0]["result"], json!("added"));
    assert_eq!(synced["outcomes"][0]["path"], json!(PLANS));

    let moved = post(
        &server,
        &authorization,
        "/api/v1/sync",
        hook(json!([
            present("d.md", &large),
            {"change": "deleted", "path": PLANS, "name": "a.md"}
        ])),
    )
    .await;

    assert_eq!(moved.status, 200, "{}", moved.body);
    assert_eq!(
        json(&moved)["outcomes"],
        json!([{
            "path": PLANS,
            "name": "d.md",
            "record": synced["outcomes"][0]["record"],
            "redacted": [],
            "result": "moved",
            "from_path": PLANS,
            "from_name": "a.md"
        }])
    );

    let pulled = post(
        &server,
        &authorization,
        "/api/v1/sync/pull",
        json!({"cwd": "/home/me/dedoduro", "git_remote": REMOTE}),
    )
    .await;

    assert_eq!(pulled.status, 200, "{}", pulled.body);
    let pulled = json(&pulled);
    assert_eq!(pulled["project"], json!(project));
    assert_eq!(pulled["documents"].as_array().unwrap().len(), 3);
    assert_eq!(pulled["documents"][0]["name"], json!("b.md"));
    assert_eq!(pulled["documents"][0]["redacted"], json!(false));
    assert_eq!(pulled["obsolete"], json!(0));

    let deletion = json!([{"change": "deleted", "path": PLANS, "name": "b.md"}]);
    post(&server, &authorization, "/api/v1/sync", hook(deletion)).await;
    let place = json!({"cwd": "/home/me/dedoduro", "git_remote": REMOTE});
    let mut with_obsolete = place.clone();
    with_obsolete["obsolete"] = json!(true);

    for (body, listed) in [(place, 2), (with_obsolete, 3)] {
        let answer = post(&server, &authorization, "/api/v1/sync/pull", body).await;

        assert_eq!(json(&answer)["obsolete"], json!(1), "{}", answer.body);
        let documents = json(&answer)["documents"].clone();
        assert_eq!(documents.as_array().unwrap().len(), listed);
        assert_eq!(documents[0]["obsolete"], json!(listed == 3));
    }

    let unknown = post(
        &server,
        &authorization,
        "/api/v1/sync",
        json!({"changes": [], "cwd": "/home/me/elsewhere"}),
    )
    .await;

    assert_eq!(unknown.status, 422, "{}", unknown.body);
    assert_eq!(json(&unknown)["error"], json!("no_project"));
}

#[tokio::test]
async fn sync_and_pull_refuse_a_repository_the_project_does_not_list() {
    let Some(server) = server().await else {
        return;
    };
    let (authorization, project) = diary(&server).await;
    let refs = json!({"id": project, "add_refs": [{"kind": "path", "value": "~/work"}]});
    let set = post(&server, &authorization, "/api/v1/set", refs).await;
    assert_eq!(set.status, 200, "{}", set.body);
    let place =
        json!({"changes": [], "cwd": "~/work/web", "git_remote": "git@github.com:x/web.git"});

    for path in ["/api/v1/sync", "/api/v1/sync/pull"] {
        let answer = post(&server, &authorization, path, place.clone()).await;

        assert_eq!(answer.status, 422, "{}", answer.body);
        assert_eq!(json(&answer)["error"], json!("unclear_repository"));
        let message = json(&answer)["message"].as_str().unwrap().to_owned();
        assert!(message.contains("the project dedoduro"), "{message}");
    }
}

#[tokio::test]
async fn sync_route_keeps_existing_documents_change_by_change() {
    let Some(server) = server().await else {
        return;
    };
    let (authorization, _) = diary(&server).await;
    let batch = |changes: Value| json!({"changes": changes, "git_remote": REMOTE});
    let newer = json!([present("a.md", "newer"), present("b.md", "old")]);
    post(&server, &authorization, "/api/v1/sync", batch(newer)).await;
    let mut older = present("a.md", "older");
    older["keep_existing"] = json!(true);

    let answer = post(
        &server,
        &authorization,
        "/api/v1/sync",
        batch(json!([older, present("b.md", "new")])),
    )
    .await;

    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(json(&answer)["outcomes"][0]["result"], json!("kept"));
    assert_eq!(json(&answer)["outcomes"][1]["result"], json!("updated"));
}

#[tokio::test]
async fn sync_refuses_more_than_one_hundred_changes() {
    let Some(server) = server().await else {
        return;
    };
    let (authorization, _) = diary(&server).await;
    let changes = |count: usize| {
        (0..count)
            .map(|number| present(&format!("{number}.md"), "body"))
            .collect::<Vec<_>>()
    };
    let too_large = vec![
        present("small.md", "body"),
        present("large.md", &"x".repeat(1024 * 1024 + 1)),
    ];

    for refused in [changes(101), too_large] {
        let answer = post(
            &server,
            &authorization,
            "/api/v1/sync",
            json!({"changes": refused, "git_remote": REMOTE}),
        )
        .await;

        assert_eq!(answer.status, 400, "{}", answer.body);
        assert_eq!(json(&answer)["error"], json!("invalid_argument"));
    }
    assert_eq!(
        server
            .count("SELECT count(*) FROM record_current WHERE kind = 'document'")
            .await,
        0
    );

    let accepted = post(
        &server,
        &authorization,
        "/api/v1/sync",
        json!({"changes": changes(100), "git_remote": REMOTE}),
    )
    .await;

    assert_eq!(accepted.status, 200, "{}", accepted.body);
}
