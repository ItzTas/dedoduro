use dedodurod_test_support::{Answer, TestServer, server, server_in_zone};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Harness {
    server: TestServer,
    bearer: String,
}

async fn harness_of(server: Option<TestServer>) -> Option<Harness> {
    let server = server?;
    let token = server.token("laptop").await;
    Some(Harness {
        server,
        bearer: format!("Bearer {}", token.expose()),
    })
}

async fn harness() -> Option<Harness> {
    harness_of(server().await).await
}

fn json_of(answer: &Answer) -> Value {
    serde_json::from_str(&answer.body).unwrap()
}

impl Harness {
    async fn get(&self, path: &str) -> Answer {
        self.server.get(path, Some(&self.bearer)).await
    }

    async fn post(&self, path: &str, body: Value) -> Answer {
        let body = body.to_string();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: dedoduro\r\nConnection: close\r\nAuthorization: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            self.bearer,
            body.len()
        );
        let mut stream = TcpStream::connect(self.server.address).await.unwrap();
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(body.as_bytes()).await.unwrap();
        let mut text = String::new();
        stream.read_to_string(&mut text).await.unwrap();
        let (headers, body) = text.split_once("\r\n\r\n").unwrap();
        Answer {
            status: headers.split(' ').nth(1).unwrap().parse().unwrap(),
            headers: headers.to_ascii_lowercase(),
            body: body.to_owned(),
        }
    }

    async fn added(&self, body: Value) -> String {
        let answer = self.post("/api/v1/add", body).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        json_of(&answer)["id"].as_str().unwrap().to_owned()
    }

    async fn project(&self, title: &str) -> String {
        self.added(json!({"kind": "project", "project": "none", "title": title}))
            .await
    }

    async fn reminder(&self, project: &str, title: &str, at: &str, who: &str) -> String {
        self.added(json!({
            "kind": "reminder", "project": project, "title": title,
            "data": {"at": at, "who": who}
        }))
        .await
    }
}

#[tokio::test]
async fn schedule_returns_occurrences_within_window() {
    let Some(harness) = harness().await else {
        return;
    };
    let alpha = harness.project("alpha").await;
    let soon = harness
        .reminder(&alpha, "check CI", "2026-12-15T10:05:00Z", "agent")
        .await;
    harness
        .reminder(&alpha, "renew cert", "2026-12-15T10:50:00Z", "owner")
        .await;
    harness
        .reminder(&alpha, "beyond", "2026-12-15T12:00:00Z", "owner")
        .await;
    let loose = harness
        .reminder("none", "call back", "2026-12-15T09:00:00Z", "anyone")
        .await;

    let answer = harness.get("/api/v1/notify/schedule?within=3600").await;

    assert_eq!(answer.status, 200, "{}", answer.body);
    let body = json_of(&answer);
    assert_eq!(body["now"], "2026-12-15T10:00:00Z");
    let occurrences = body["occurrences"].as_array().unwrap();
    let titles: Vec<&str> = occurrences
        .iter()
        .map(|entry| entry["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, vec!["call back", "check CI", "renew cert"]);
    assert_eq!(
        occurrences[1],
        json!({
            "reminder": soon,
            "occurrence": "2026-12-15T10:05:00Z",
            "project": {"id": alpha, "name": "alpha"},
            "title": "check CI",
            "who": "agent",
            "delivered": []
        })
    );
    assert_eq!(occurrences[0]["reminder"], loose);
    assert_eq!(occurrences[0]["project"], Value::Null);
}

#[tokio::test]
async fn schedule_refuses_a_bad_window() {
    let Some(harness) = harness().await else {
        return;
    };

    for query in [
        "",
        "?within=0",
        "?within=86401",
        "?within=-5",
        "?within=soon",
        "?within=",
    ] {
        let answer = harness
            .get(&format!("/api/v1/notify/schedule{query}"))
            .await;

        assert_eq!(answer.status, 400, "{query}: {}", answer.body);
        assert_eq!(json_of(&answer)["error"], "invalid_argument", "{query}");
    }
    let widest = harness.get("/api/v1/notify/schedule?within=86400").await;
    assert_eq!(widest.status, 200, "{}", widest.body);
}

#[tokio::test]
async fn delivered_twice_is_not_new() {
    let Some(harness) = harness().await else {
        return;
    };
    let alpha = harness.project("alpha").await;
    let reminder = harness
        .reminder(&alpha, "check CI", "2026-12-15T10:05:00Z", "agent")
        .await;
    let body = json!({
        "reminder": reminder,
        "occurrence": "2026-12-15T10:05:00Z",
        "channel": "inbox"
    });

    let first = harness.post("/api/v1/notify/delivered", body.clone()).await;
    let second = harness.post("/api/v1/notify/delivered", body).await;
    let unknown = harness
        .post(
            "/api/v1/notify/delivered",
            json!({
                "reminder": "01939a4e-0000-7000-8000-0000000000aa",
                "occurrence": "2026-12-15T10:05:00Z",
                "channel": "inbox"
            }),
        )
        .await;
    let wrong_channel = harness
        .post(
            "/api/v1/notify/delivered",
            json!({"reminder": reminder, "occurrence": "2026-12-15T10:05:00Z", "channel": "phone"}),
        )
        .await;

    assert_eq!(json_of(&first), json!({"new": true}));
    assert_eq!(json_of(&second), json!({"new": false}));
    assert_eq!(unknown.status, 404, "{}", unknown.body);
    assert_eq!(wrong_channel.status, 400, "{}", wrong_channel.body);
    let schedule = harness.get("/api/v1/notify/schedule?within=3600").await;
    assert_eq!(
        json_of(&schedule)["occurrences"][0]["delivered"],
        json!(["inbox"])
    );
}

#[tokio::test]
async fn due_lists_every_project_without_filter() {
    let Some(harness) = harness().await else {
        return;
    };
    let alpha = harness.project("alpha").await;
    let beta = harness.project("beta").await;
    harness
        .reminder(&alpha, "check CI", "2026-12-15T09:00:00Z", "agent")
        .await;
    harness
        .reminder(&beta, "renew cert", "2026-12-15T08:00:00Z", "owner")
        .await;
    harness
        .reminder("none", "call back", "2026-12-15T09:30:00Z", "anyone")
        .await;
    harness
        .reminder(&alpha, "next week", "2026-12-22T09:00:00Z", "agent")
        .await;

    let every = harness.get("/api/v1/reminders/due").await;
    let only_alpha = harness.get("/api/v1/reminders/due?project=alpha").await;
    let unknown = harness.get("/api/v1/reminders/due?project=nowhere").await;

    let every = json_of(&every);
    assert_eq!(every["now"], "2026-12-15T10:00:00Z");
    let seen: Vec<(&str, Option<&str>, &str)> = every["reminders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["title"].as_str().unwrap(),
                entry["project"].as_str(),
                entry["who"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        vec![
            ("renew cert", Some("beta"), "owner"),
            ("check CI", Some("alpha"), "agent"),
            ("call back", None, "anyone"),
        ]
    );
    let alpha_titles: Vec<String> = json_of(&only_alpha)["reminders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["title"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(alpha_titles, vec!["check CI"]);
    assert_eq!(unknown.status, 404, "{}", unknown.body);
}

#[tokio::test]
async fn edit_of_a_repeating_reminder_answers_its_next_date() {
    let Some(harness) = harness_of(server_in_zone("America/Sao_Paulo").await).await else {
        return;
    };
    let id = harness
        .added(json!({
            "kind": "reminder", "project": "none", "title": "pay rent",
            "data": {"at": "2026-12-10T12:00:00Z", "repeat": "monthly"}
        }))
        .await;
    let current = json_of(&harness.post("/api/v1/get", json!({"id": id})).await);

    let edited = harness
        .post(
            "/api/v1/edit",
            json!({"id": id, "base_version": current["version"]["id"], "status": "done"}),
        )
        .await;

    assert_eq!(edited.status, 200, "{}", edited.body);
    assert_eq!(json_of(&edited)["next"], "2027-01-10 09:00");
}
