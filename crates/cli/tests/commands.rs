mod support;

use dedoduro_cli::TokenStore;
use serde_json::json;
use support::{Sandbox, server};

fn stored_token(sandbox: &Sandbox, server: &str) -> Option<String> {
    let token = sandbox.store.get(server).unwrap();
    token.map(|token| token.expose().to_owned())
}

const OFFLINE: &str = "http://127.0.0.1:1";

#[test]
fn auth_header_prints_bearer_line_only() {
    let sandbox = Sandbox::logged_in(OFFLINE, "ddr_secret");

    let outcome = sandbox.run(&["auth", "header"], "");

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "Authorization: Bearer ddr_secret\n");
    assert_eq!(outcome.stderr, "");
}

#[test]
fn auth_header_json_prints_the_headers_object() {
    let sandbox = Sandbox::logged_in(OFFLINE, "ddr_secret");

    let outcome = sandbox.run(&["auth", "header", "--json"], "");

    assert_eq!(outcome.code, 0);
    assert_eq!(
        outcome.stdout,
        "{\"Authorization\":\"Bearer ddr_secret\"}\n"
    );
}

#[test]
fn logout_deletes_the_stored_token() {
    let sandbox = Sandbox::logged_in(OFFLINE, "ddr_secret");

    let outcome = sandbox.run(&["logout"], "");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("Logged out of {OFFLINE}\n"));
    assert_eq!(stored_token(&sandbox, OFFLINE), None);
}

#[test]
fn logout_without_a_login_says_so() {
    let sandbox = Sandbox::new();

    let outcome = sandbox.run(&["logout"], "");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Not logged in\n");
}

#[test]
fn auth_header_without_a_token_fails() {
    let sandbox = Sandbox::new();

    let outcome = sandbox.run(&["auth", "header"], "");

    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome.stderr.contains("not logged in"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn login_stores_token_in_keyring() {
    let Some(server) = server() else { return };
    let sandbox = Sandbox::new();

    let outcome = sandbox.run(
        &["login", "--server", &server.url],
        &format!("{}\n", server.token),
    );

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(
        stored_token(&sandbox, &server.url),
        Some(server.token.clone())
    );
    assert!(!outcome.stdout.contains(&server.token));
    assert!(!outcome.stderr.contains(&server.token));
    let config = std::fs::read_to_string(sandbox.dirs.config.join("config.toml")).unwrap();
    assert!(config.contains(&server.url), "{config}");
    assert!(!config.contains(&server.token));
}

#[test]
fn login_rejects_a_token_the_server_refuses() {
    let Some(server) = server() else { return };
    let sandbox = Sandbox::new();

    let outcome = sandbox.run(&["login", "--server", &server.url], "ddr_wrong\n");

    assert_eq!(outcome.code, 1);
    assert!(
        outcome
            .stderr
            .contains("the server did not accept the token"),
        "{}",
        outcome.stderr
    );
    assert!(!outcome.stderr.contains("ddr_wrong"));
    assert_eq!(stored_token(&sandbox, &server.url), None);
    assert!(!sandbox.dirs.config.join("config.toml").exists());
}

#[test]
fn login_needs_a_server_address() {
    let sandbox = Sandbox::new();

    let without = sandbox.run(&["login"], "ddr_token\n");
    let invalid = sandbox.run(&["login", "--server", "not a url"], "ddr_token\n");

    assert_eq!(without.code, 1);
    assert!(without.stderr.contains("--server"), "{}", without.stderr);
    assert_eq!(invalid.code, 1);
}

#[test]
fn search_prints_hits() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let added = server.post(
        "/api/v1/add",
        json!({"kind": "note", "project": "none", "title": "Needle note", "body": "alpha needle"}),
    );

    let found = sandbox.run(&["search", "needle"], "");
    let filtered = sandbox.run(&["search", "needle", "--kind", "error"], "");

    assert_eq!(found.code, 0, "{}", found.stderr);
    assert!(found.stdout.contains("Needle note"), "{}", found.stdout);
    assert!(
        found.stdout.contains(added["id"].as_str().unwrap()),
        "{}",
        found.stdout
    );
    assert_eq!(filtered.stdout, "No results.\n");
}

#[test]
fn status_prints_the_full_panel() {
    let Some(server) = server() else { return };
    let mut sandbox = server.sandbox();
    server.project("alpha", "~/work");

    let inside = sandbox.run(&["status"], "");
    sandbox.cwd = sandbox.dirs.home.clone();
    let outside = sandbox.run(&["status"], "");

    assert!(inside.stdout.starts_with("# alpha\n"), "{}", inside.stdout);
    assert_eq!(outside.stdout, "No project matches this folder.\n");
}

#[test]
fn ls_and_tree_list_the_project() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    for (path, name) in [("docs/guide/", "intro"), ("docs/", "index"), ("", "readme")] {
        server.post(
            "/api/v1/add",
            json!({"kind": "note", "cwd": "~/work", "path": path, "name": name, "body": "text"}),
        );
    }
    for _ in 0..25 {
        server.post(
            "/api/v1/add",
            json!({"kind": "test_run", "cwd": "~/work", "title": "cargo test on local", "data": {"mode": "automated", "recorded_by": "hook"}}),
        );
    }

    let root = sandbox.run(&["ls"], "");
    let docs = sandbox.run(&["ls", "docs/"], "");
    let tree = sandbox.run(&["tree"], "");

    assert!(root.stdout.contains("docs/  (2)"), "{}", root.stdout);
    assert!(root.stdout.contains("readme"), "{}", root.stdout);
    assert!(!root.stdout.contains("cargo test"), "{}", root.stdout);
    assert!(docs.stdout.contains("docs/guide/  (1)"), "{}", docs.stdout);
    assert!(docs.stdout.contains("index"), "{}", docs.stdout);
    assert!(
        tree.stdout
            .contains("docs/  (2)\n  docs/guide/  (1)\n    intro"),
        "{}",
        tree.stdout
    );
    assert!(tree.stdout.contains("\nreadme"), "{}", tree.stdout);
}

#[test]
fn report_prints_markdown() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    server.post(
        "/api/v1/add",
        json!({"kind": "error", "data": {"message": "disk full"}, "cwd": "~/work"}),
    );
    server.advance(60);

    let outcome = sandbox.run(&["report", "--since", "2026-12-01"], "");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(
        outcome.stdout.starts_with("# Report: alpha"),
        "{}",
        outcome.stdout
    );
    assert!(outcome.stdout.contains("disk full"), "{}", outcome.stdout);
}

#[test]
fn api_errors_print_the_server_message() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();

    let outcome = sandbox.run(&["report", "--since", "yesterday"], "");
    let refused = sandbox.run(&["token", "revoke", "missing"], "");

    assert_eq!(outcome.code, 1);
    assert!(outcome.stderr.contains("yesterday"), "{}", outcome.stderr);
    assert_eq!(refused.code, 1);
    assert!(!refused.stderr.trim().is_empty());
}

#[test]
fn token_list_prints_labels() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();

    let outcome = sandbox.run(&["token", "list"], "");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(outcome.stdout.starts_with("laptop  "), "{}", outcome.stdout);
    assert!(outcome.stdout.contains("active"), "{}", outcome.stdout);
    assert!(!outcome.stdout.contains(&server.token));
}

#[test]
fn token_revoke_prints_the_confirmation_link() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();

    let outcome = sandbox.run(&["token", "revoke", "laptop"], "");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .contains(&format!("Confirm it at {}/confirm/", server.url)),
        "{}",
        outcome.stdout
    );
}

#[test]
fn confirm_opens_the_confirmation_link() {
    let sandbox = Sandbox::logged_in("https://dedoduro.test", "ddr_token");

    let outcome = sandbox.run(&["confirm", "0192-abc"], "");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(
        *sandbox.opener.opened.borrow(),
        vec!["https://dedoduro.test/confirm/0192-abc".to_owned()]
    );
}
