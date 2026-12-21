mod support;

use serde_json::json;
use support::{Server, server};

fn reminder(server: &Server, project: &str, title: &str, at: &str, who: &str) {
    server.post(
        "/api/v1/add",
        json!({
            "kind": "reminder", "project": project, "title": title,
            "data": {"at": at, "who": who}
        }),
    );
}

#[test]
fn due_groups_by_project_owner_first() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let beta = server.project("beta", "~/beta");
    let alpha = server.project("alpha", "~/alpha");
    reminder(&server, &alpha, "check CI", "2026-12-15T09:00:00Z", "agent");
    reminder(
        &server,
        &alpha,
        "renew cert",
        "2026-12-15T08:00:00Z",
        "owner",
    );
    reminder(&server, &alpha, "ping", "2026-12-15T07:00:00Z", "anyone");
    reminder(&server, &alpha, "tomorrow", "2026-12-16T09:00:00Z", "owner");
    reminder(&server, &beta, "pay rent", "2026-12-15T09:59:30Z", "owner");
    reminder(
        &server,
        "none",
        "call back",
        "2026-12-13T10:00:00Z",
        "anyone",
    );
    server.advance(1800);

    let outcome = sandbox.run(&["due"], "");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "alpha\n  - renew cert (owner, 2h late)\n  - ping (anyone, 3h late)\n  - check CI (agent, 1h late)\n\nbeta\n  - pay rent (owner, 30m late)\n\nNo project\n  - call back (anyone, 2d late)\n"
    );
}

#[test]
fn due_with_a_project_lists_only_that_project() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let beta = server.project("beta", "~/beta");
    let alpha = server.project("alpha", "~/alpha");
    reminder(&server, &alpha, "check CI", "2026-12-15T09:00:00Z", "agent");
    reminder(&server, &beta, "pay rent", "2026-12-15T09:00:00Z", "owner");

    let outcome = sandbox.run(&["due", "--project", "beta"], "");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "beta\n  - pay rent (owner, 1h late)\n");
}

#[test]
fn due_with_nothing_due_says_so() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();

    let outcome = sandbox.run(&["due"], "");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "Nothing is due.\n");
}
