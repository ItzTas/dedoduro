mod support;

use serde_json::{Value, json};
use support::{Sandbox, Server, server};

const NEXTEST: &str = include_str!("../../core/testdata/junit/nextest.xml");

fn write_report(sandbox: &Sandbox, name: &str, xml: &str) {
    std::fs::write(sandbox.cwd.join(name), xml).unwrap();
}

fn run_id(stdout: &str) -> String {
    stdout
        .strip_prefix("test run ")
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .to_owned()
}

fn record(server: &Server, id: &str) -> Value {
    server.post("/api/v1/get", json!({"id": id}))
}

#[test]
fn import_prints_summary_and_links_xml() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let project = server.project("alpha", "~/work");
    write_report(&sandbox, "junit.xml", NEXTEST);

    let outcome = sandbox.run(
        &[
            "test",
            "import",
            "junit.xml",
            "--command",
            "cargo nextest run",
            "--environment",
            "ci",
        ],
        "",
    );

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .ends_with(": failed (1 failed, 3 passed, 1 skipped)\n"),
        "{}",
        outcome.stdout
    );
    let run = record(&server, &run_id(&outcome.stdout));
    assert_eq!(run["project"], project);
    assert_eq!(run["version"]["title"], "cargo nextest run on ci");
    assert_eq!(run["version"]["status"], "finished");
    assert_eq!(run["version"]["data"]["command"], "cargo nextest run");
    assert_eq!(run["version"]["data"]["environment"], "ci");
    assert_eq!(run["links_in"][0]["kind"], "attached_to");
    assert_eq!(run["links_in"][0]["record_kind"], "file");
    let file = record(&server, run["links_in"][0]["record"].as_str().unwrap());
    let name = file["version"]["name"].as_str().unwrap();
    assert!(
        name.starts_with("junit-") && name.ends_with("Z.xml"),
        "{name}"
    );
    assert_eq!(file["version"]["path"], "test-runs/");
}

#[test]
fn import_defaults_title_and_links_the_procedure() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    let procedure = server.post(
        "/api/v1/add",
        json!({"kind": "document", "project": "alpha", "title": "Smoke procedure"}),
    );
    write_report(&sandbox, "nextest.xml", NEXTEST);

    let outcome = sandbox.run(
        &[
            "test",
            "import",
            "nextest.xml",
            "--executes",
            procedure["id"].as_str().unwrap(),
        ],
        "",
    );

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    let run = record(&server, &run_id(&outcome.stdout));
    assert_eq!(run["version"]["title"], "nextest on local");
    assert_eq!(run["links_out"][0]["kind"], "executes");
    assert_eq!(run["links_out"][0]["record"], procedure["id"]);
}

#[test]
fn later_imports_are_recorded_later() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(&sandbox, "first.xml", NEXTEST);
    write_report(&sandbox, "second.xml", NEXTEST);

    let first = sandbox.run(&["test", "import", "first.xml"], "");
    server.advance(60);
    let second = sandbox.run(&["test", "import", "second.xml"], "");

    assert_eq!(first.code, 0, "{}", first.stderr);
    assert_eq!(second.code, 0, "{}", second.stderr);
    let first = record(&server, &run_id(&first.stdout));
    let second = record(&server, &run_id(&second.stdout));
    let created = |run: &Value| {
        time::OffsetDateTime::parse(
            run["created_at"].as_str().unwrap(),
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap()
    };
    assert_eq!(
        created(&second) - created(&first),
        time::Duration::seconds(60)
    );
}

#[test]
fn import_of_a_missing_file_fails_before_any_request() {
    let sandbox = Sandbox::logged_in("http://127.0.0.1:1", "ddr_secret");

    let outcome = sandbox.run(&["test", "import", "nope.xml"], "");

    assert_eq!(outcome.code, 1);
    assert!(outcome.stderr.contains("nope.xml"), "{}", outcome.stderr);
}

#[test]
fn import_of_a_malformed_report_is_refused() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(
        &sandbox,
        "bad.xml",
        r#"<testsuites><testsuite name="s"><testcase name="t"><failure message="x">"#,
    );

    let outcome = sandbox.run(&["test", "import", "bad.xml"], "");

    assert_eq!(outcome.code, 1);
    assert!(outcome.stderr.contains("failure"), "{}", outcome.stderr);
}
