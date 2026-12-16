use dedoduro_core::secret::Secret;
use dedodurod_test_support::{TestServer, server};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

fn bearer(token: &Secret) -> String {
    format!("Bearer {}", token.expose())
}

async fn last_used(server: &TestServer, label: &str) -> Option<OffsetDateTime> {
    let row = server
        .db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT last_used_at FROM tokens WHERE label = $1",
            [label.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    row.try_get("", "last_used_at").unwrap()
}

#[tokio::test]
async fn missing_token_is_401() {
    let Some(server) = server().await else { return };

    let answer = server.get("/api/v1/tokens", None).await;

    assert_eq!(answer.status, 401);
    assert!(answer.headers.contains("www-authenticate: bearer"));
}

#[tokio::test]
async fn wrong_token_is_401() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;
    let tampered = format!("{}x", token.expose());

    let missing = server.get("/api/v1/tokens", None).await;
    let unknown = server
        .get("/api/v1/tokens", Some("Bearer ddr_unknown"))
        .await;
    let altered = server
        .get("/api/v1/tokens", Some(&format!("Bearer {tampered}")))
        .await;
    let wrong_scheme = server
        .get("/api/v1/tokens", Some(&format!("Basic {}", token.expose())))
        .await;

    let unprefixed = server.get("/api/v1/tokens", Some("Bearer abc")).await;
    let valid = bearer(&token);
    let twice = server
        .get_with("/api/v1/tokens", &[valid.as_str(), valid.as_str()])
        .await;

    for answer in [
        &missing,
        &unknown,
        &altered,
        &wrong_scheme,
        &unprefixed,
        &twice,
    ] {
        assert_eq!(answer.status, 401);
        assert!(answer.headers.contains("www-authenticate: bearer"));
        assert_eq!(answer.body, missing.body);
    }
}

#[tokio::test]
async fn scheme_is_case_insensitive_and_healthz_stays_public() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;

    let lower = server
        .get(
            "/api/v1/tokens",
            Some(&format!("bearer {}", token.expose())),
        )
        .await;
    let health = server.get("/healthz", None).await;

    assert_eq!(lower.status, 200);
    assert_eq!(health.status, 200);
    assert_eq!(health.body, "ok");
}

#[tokio::test]
async fn unmatched_paths_need_a_token() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;

    let anonymous = server.get("/nope", None).await;
    let authenticated = server.get("/nope", Some(&bearer(&token))).await;

    assert_eq!(anonymous.status, 401);
    assert_eq!(authenticated.status, 404);
}

#[tokio::test]
async fn revoked_token_is_401() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;
    let before = server.get("/api/v1/tokens", Some(&bearer(&token))).await;
    server.revoke("laptop").await;

    let after = server.get("/api/v1/tokens", Some(&bearer(&token))).await;
    let missing = server.get("/api/v1/tokens", None).await;

    assert_eq!(before.status, 200);
    assert_eq!(after.status, 401);
    assert!(after.headers.contains("www-authenticate: bearer"));
    assert_eq!(after.body, missing.body);
}

#[tokio::test]
async fn valid_token_reaches_api() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;
    server.token("phone").await;
    server.revoke("phone").await;

    let answer = server.get("/api/v1/tokens", Some(&bearer(&token))).await;

    assert_eq!(answer.status, 200);
    assert!(answer.headers.contains("application/json"));
    let tokens: Value = serde_json::from_str(&answer.body).unwrap();
    let laptop = tokens
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["label"] == "laptop")
        .unwrap();
    let phone = tokens
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["label"] == "phone")
        .unwrap();
    assert_eq!(
        laptop["created_at"],
        server.now().format(&Rfc3339).unwrap().as_str()
    );
    assert_eq!(laptop["revoked_at"], Value::Null);
    assert_eq!(laptop["client"], Value::Null);
    assert!(phone["revoked_at"].is_string());
    assert!(!answer.body.contains("hash"));
}

#[tokio::test]
async fn token_is_stored_as_hash_only() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;

    let row = server
        .db
        .connection()
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT count(*) AS total, \
             count(*) FILTER (WHERE tokens::text LIKE '%' || $1 || '%') AS leaked, \
             count(*) FILTER (WHERE hash = sha256(convert_to($1, 'UTF8'))) AS hashed \
             FROM tokens",
            [token.expose().into()],
        ))
        .await
        .unwrap()
        .unwrap();

    assert_eq!(row.try_get::<i64>("", "total").unwrap(), 1);
    assert_eq!(row.try_get::<i64>("", "leaked").unwrap(), 0);
    assert_eq!(row.try_get::<i64>("", "hashed").unwrap(), 1);
}

#[tokio::test]
async fn token_has_prefix_and_unpadded_url_safe_body() {
    let Some(server) = server().await else { return };

    let token = server.token("laptop").await;

    let body = token.expose().strip_prefix("ddr_").unwrap();
    assert_eq!(body.len(), 43);
    assert!(
        body.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    );
}

#[tokio::test]
async fn last_use_is_recorded_at_most_once_a_minute() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;
    let header = bearer(&token);
    let first_use = server.now();
    assert_eq!(last_used(&server, "laptop").await, None);

    server.get("/api/v1/tokens", Some(&header)).await;
    assert_eq!(last_used(&server, "laptop").await, Some(first_use));

    server.advance(59);
    server.get("/api/v1/tokens", Some(&header)).await;
    assert_eq!(last_used(&server, "laptop").await, Some(first_use));

    server.advance(1);
    server.get("/api/v1/tokens", Some(&header)).await;
    assert_eq!(last_used(&server, "laptop").await, Some(server.now()));
}

struct Setup {
    dir: PathBuf,
}

impl Setup {
    fn new(database_url: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "dedoduro-auth-{}",
            dedoduro_core::ids::RecordId::new()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("database-url"), database_url).unwrap();
        fs::write(
            dir.join("dedodurod.toml"),
            format!(
                "public_url = \"https://diary.example\"\ndatabase_url_file = \"{}\"\n",
                dir.join("database-url").display()
            ),
        )
        .unwrap();
        Self { dir }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_dedodurod"))
            .args(args)
            .env("DEDODUROD_CONFIG", self.dir.join("dedodurod.toml"))
            .env_remove("DATABASE_URL")
            .output()
            .unwrap()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn token_create_prints_once() {
    let Some(server) = server().await else { return };
    let setup = Setup::new(server.db.url());

    let created = setup.run(&["token", "create", "--label", "laptop"]);
    let listed = setup.run(&["token", "list"]);
    let duplicate = setup.run(&["token", "create", "--label", "laptop"]);

    assert!(created.status.success());
    let stdout = String::from_utf8(created.stdout).unwrap();
    let token = stdout.strip_suffix('\n').unwrap();
    assert!(token.starts_with("ddr_"));
    assert!(!token.contains('\n'));
    assert!(!String::from_utf8_lossy(&created.stderr).contains(token));
    assert!(listed.status.success());
    let listing = String::from_utf8(listed.stdout).unwrap();
    assert!(listing.contains("laptop"));
    assert!(!listing.contains(token));
    assert!(!duplicate.status.success());
    assert!(duplicate.stdout.is_empty());
    let answer = server
        .get("/api/v1/tokens", Some(&format!("Bearer {token}")))
        .await;
    assert_eq!(answer.status, 200);
}

#[tokio::test]
async fn token_revoke_cuts_access() {
    let Some(server) = server().await else { return };
    let setup = Setup::new(server.db.url());
    let created = setup.run(&["token", "create", "--label", "laptop"]);
    let stdout = String::from_utf8(created.stdout).unwrap();
    let header = format!("Bearer {}", stdout.trim_end());

    let revoked = setup.run(&["token", "revoke", "--label", "laptop"]);
    let again = setup.run(&["token", "revoke", "--label", "laptop"]);
    let unknown = setup.run(&["token", "revoke", "--label", "phone"]);

    assert!(revoked.status.success());
    assert!(!again.status.success());
    assert!(!unknown.status.success());
    assert_eq!(
        server.get("/api/v1/tokens", Some(&header)).await.status,
        401
    );
}

#[tokio::test]
async fn revoked_label_can_be_created_again() {
    let Some(server) = server().await else { return };
    let setup = Setup::new(server.db.url());
    let first = setup.run(&["token", "create", "--label", "laptop"]);
    let revoked = setup.run(&["token", "revoke", "--label", "laptop"]);

    let second = setup.run(&["token", "create", "--label", "laptop"]);
    let third = setup.run(&["token", "create", "--label", "laptop"]);
    let listed = setup.run(&["token", "list"]);

    assert!(first.status.success());
    assert!(revoked.status.success());
    assert!(second.status.success());
    assert!(!third.status.success());
    let listing = String::from_utf8(listed.stdout).unwrap();
    let rows: Vec<&str> = listing
        .lines()
        .filter(|line| line.starts_with("laptop\t"))
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.iter().filter(|r| r.ends_with("\trevoked")).count(), 1);
    assert_eq!(rows.iter().filter(|r| r.ends_with("\tactive")).count(), 1);
}

#[tokio::test]
async fn database_failure_while_checking_a_token_answers_the_internal_envelope() {
    let Some(server) = server().await else { return };
    let token = server.token("laptop").await;
    server.db.connection().clone().close().await.unwrap();

    let answer = server.get("/api/v1/tokens", Some(&bearer(&token))).await;

    assert_eq!(answer.status, 500);
    let body: Value = serde_json::from_str(&answer.body).unwrap();
    assert_eq!(body["error"], "internal");
    assert_eq!(
        body["message"],
        "internal error; the server log has the details"
    );
}
