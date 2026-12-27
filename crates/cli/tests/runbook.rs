#[path = "support/runbook.rs"]
mod interactive;
mod support;

use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use dedoduro_cli::Terminal;
use dedodurod::storage::Storage;
use interactive::{Quiet, run_interactive, server_without_storage};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufRead, Cursor, Read};
use support::{Sandbox, Server, server, server_with};
use tokio::runtime::Runtime;

const TWO_STEPS: &str = "# Deploy\n\n## Greet\n\n```bash {step=greet}\necho hello | tee greeting.txt\n```\n\n## Part\n\n```sh {step=part}\necho bye >&2\n```\n";

fn runbook(server: &Server, project: &str, body: &str) -> String {
    add_runbook(server, "Restart", project, body)
}

fn add_runbook(server: &Server, title: &str, project: &str, body: &str) -> String {
    let added = server.post(
        "/api/v1/add",
        json!({
            "kind": "document", "type": "runbook", "title": title,
            "project": project, "body": body
        }),
    );
    added["id"].as_str().unwrap().to_owned()
}

fn download(server: &Server, record: &str) -> String {
    reqwest::blocking::Client::new()
        .get(format!("{}/files/{record}", server.url))
        .bearer_auth(&server.token)
        .send()
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .unwrap()
}

fn record(server: &Server, id: &str) -> Value {
    server.post("/api/v1/get", json!({"id": id}))
}

fn linked(record: &Value, kind: &str) -> Vec<String> {
    record["links_in"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|link| link["kind"] == kind)
        .map(|link| link["record"].as_str().unwrap().to_owned())
        .collect()
}

fn logs(server: &Server, runbook: &str) -> Vec<Value> {
    let mut logs: Vec<Value> = linked(&record(server, runbook), "relates_to")
        .iter()
        .map(|id| record(server, id))
        .collect();
    logs.sort_by_key(|log| log["version"]["title"].as_str().unwrap().to_owned());
    logs
}

fn titles(logs: &[Value]) -> Vec<&str> {
    logs.iter()
        .map(|log| log["version"]["title"].as_str().unwrap())
        .collect()
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value["version"][field].as_str().unwrap()
}

#[test]
fn runbook_asks_before_each_step_and_logs_runs() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let project = server.project("alpha", "~/work");
    let id = runbook(&server, &project, TWO_STEPS);
    server.advance(60);

    let outcome = run_interactive(&sandbox, &["runbook", &id], "y\ny\n");

    assert_eq!(outcome.stderr, "");
    assert_eq!(outcome.code, 0);
    assert_eq!(
        outcome.stdout,
        "Greet\necho hello | tee greeting.txt\nrun step greet? [y/N/q] hello\nPart\necho bye >&2\nrun step part? [y/N/q] bye\n"
    );
    assert_eq!(
        fs::read_to_string(sandbox.cwd.join("greeting.txt")).unwrap(),
        "hello\n"
    );
    let version = text(&record(&server, &id), "id").to_owned();
    let logs = logs(&server, &id);
    assert_eq!(
        titles(&logs),
        [
            "Restart: step greet exited 0",
            "Restart: step part exited 0"
        ]
    );
    for (log, (step, output)) in logs.iter().zip([("greet", "hello\n"), ("part", "bye\n")]) {
        assert_eq!(log["kind"], "log");
        assert_eq!(log["project"], project.as_str());
        assert_eq!(log["version"]["data"]["level"], "info");
        assert_eq!(
            log["version"]["data"]["occurred_at"],
            "2026-12-15T10:01:00Z"
        );
        let start = format!("Runbook dedoduro://{id}@{version}, step `{step}`, exit code 0, took ");
        assert!(
            text(log, "body").starts_with(&start),
            "{}",
            text(log, "body")
        );
        assert!(text(log, "body").ends_with(" s."), "{}", text(log, "body"));
        let files = linked(log, "attached_to");
        assert_eq!(files.len(), 1);
        let file = record(&server, &files[0]);
        let log_id = log["id"].as_str().unwrap();
        assert_eq!(text(&file, "name"), format!("{step}-{log_id}.txt"));
        assert_eq!(text(&file, "path"), "runbook-runs/");
        assert_eq!(file["version"]["data"]["mime"], "text/plain");
        assert_eq!(download(&server, &files[0]), output);
    }
}

#[test]
fn what_follows_unfinished_output_starts_on_its_own_line() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let body = "```sh {step=one}\nprintf a\n```\n\n```sh {step=two}\ntrue\n```\n";
    let id = runbook(&server, "none", body);

    let outcome = run_interactive(&sandbox, &["runbook", &id], "y\ny\n");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "printf a\nrun step one? [y/N/q] a\ntrue\nrun step two? [y/N/q] "
    );
}

#[test]
fn answer_no_skips_and_q_stops() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let body = "```sh {step=one}\necho 1 > one\n```\n\n```sh {step=two}\necho 2 > two\n```\n\n```sh {step=three}\necho 3 > three\n```\n\n```sh {step=four}\necho 4 > four\n```\n";
    let id = runbook(&server, "none", body);

    let outcome = run_interactive(&sandbox, &["runbook", &id], "n\ny\nq\ny\n");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    let ran: Vec<bool> = ["one", "two", "three", "four"]
        .iter()
        .map(|name| sandbox.cwd.join(name).exists())
        .collect();
    assert_eq!(ran, [false, true, false, false]);
    let logs = logs(&server, &id);
    assert_eq!(titles(&logs), ["Restart: step two exited 0"]);
    assert_eq!(logs[0]["project"], Value::Null);
}

#[test]
fn failing_step_stops_the_run_and_logs_error_level() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let body =
        "```sh {step=fail}\necho before\nexit 3\n```\n\n```sh {step=next}\necho after\n```\n";
    let id = runbook(&server, "none", body);

    let outcome = run_interactive(&sandbox, &["runbook", &id], "y\ny\n");

    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.stderr, "dedo: step fail exited 3\n");
    assert_eq!(
        outcome.stdout,
        "echo before\nexit 3\nrun step fail? [y/N/q] before\n"
    );
    let logs = logs(&server, &id);
    assert_eq!(titles(&logs), ["Restart: step fail exited 3"]);
    assert_eq!(logs[0]["version"]["data"]["level"], "error");
}

#[test]
fn step_ended_by_a_signal_is_logged_as_minus_one() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let id = runbook(&server, "none", "```sh {step=die}\nkill -9 $$\n```\n");

    let outcome = run_interactive(&sandbox, &["runbook", &id], "y\n");

    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.stderr, "dedo: step die exited -1\n");
    assert_eq!(titles(&logs(&server, &id)), ["Restart: step die exited -1"]);
}

#[test]
fn runbook_needs_a_terminal() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let id = runbook(&server, "none", TWO_STEPS);

    let outcome = sandbox.run(&["runbook", &id], "y\ny\n");

    assert_eq!(outcome.code, 1);
    assert_eq!(
        outcome.stderr,
        "dedo: runbook steps ask before they run; start dedo runbook from a terminal\n"
    );
    assert_eq!(outcome.stdout, "");
    assert!(logs(&server, &id).is_empty());
}

#[test]
fn document_that_is_not_a_runbook_is_refused() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let added = server.post(
        "/api/v1/add",
        json!({"kind": "document", "title": "Plain", "project": "none", "body": TWO_STEPS}),
    );
    let id = added["id"].as_str().unwrap();

    let outcome = run_interactive(&sandbox, &["runbook", id], "y\n");

    assert_eq!(outcome.code, 1);
    assert_eq!(
        outcome.stderr,
        format!("dedo: {id} is not a runbook (type: none)\n")
    );
    assert_eq!(outcome.stdout, "");
}

#[test]
fn list_prints_steps() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let id = runbook(&server, "none", TWO_STEPS);

    let all = sandbox.run(&["runbook", &format!("dedoduro://{id}"), "--list"], "");
    let chosen = sandbox.run(
        &[
            "runbook", &id, "--list", "--step", "part", "--step", "greet",
        ],
        "",
    );

    assert_eq!(all.code, 0, "{}", all.stderr);
    assert_eq!(all.stdout, "greet  bash  Greet\npart  sh  Part\n");
    assert_eq!(chosen.stdout, all.stdout);
}

#[test]
fn unknown_step_name_runs_nothing() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let id = runbook(&server, "none", TWO_STEPS);

    let outcome = run_interactive(
        &sandbox,
        &["runbook", &id, "--step", "greet", "--step", "nope"],
        "y\ny\n",
    );

    assert_eq!(outcome.code, 1);
    assert_eq!(outcome.stderr, "dedo: the runbook has no step named nope\n");
    assert_eq!(outcome.stdout, "");
    assert!(!sandbox.cwd.join("greeting.txt").exists());
    assert!(logs(&server, &id).is_empty());
}

#[test]
fn storage_off_puts_output_tail_in_the_log() {
    let Some(server) = server_without_storage() else {
        return;
    };
    let sandbox = server.sandbox();
    let body = "````bash {step=fence}\nprintf '```\\n'\n````\n\n```bash {step=long}\nprintf 'é%.0s' {1..15000}\nprintf x\n```\n";
    let id = runbook(&server, "none", body);

    let outcome = run_interactive(&sandbox, &["runbook", &id], "y\ny\n");

    assert_eq!(outcome.stderr, "");
    assert_eq!(outcome.code, 0);
    let logs = logs(&server, &id);
    let fenced = text(&logs[0], "body");
    assert!(
        fenced.ends_with(" s.\n\nOutput (last 20 KB):\n````\n```\n````"),
        "{fenced}"
    );
    let long = text(&logs[1], "body");
    let tail = format!(
        " s.\n\nOutput (last 20 KB):\n```\n{}x\n```",
        "é".repeat(10_239)
    );
    assert!(long.ends_with(&tail), "{} bytes", long.len());
}

#[test]
fn nul_in_the_output_reaches_the_log_with_storage_off() {
    let Some(server) = server_without_storage() else {
        return;
    };
    let sandbox = server.sandbox();
    let id = runbook(&server, "none", "```sh {step=nul}\nprintf 'a\\0b'\n```\n");

    let outcome = run_interactive(&sandbox, &["runbook", &id], "y\n");

    assert_eq!(outcome.stderr, "");
    assert_eq!(outcome.code, 0);
    let logs = logs(&server, &id);
    assert!(text(&logs[0], "body").ends_with("```\na\u{fffd}b\n```"));
}

struct Fake {
    _runtime: Runtime,
    url: String,
}

fn server_that_cannot_edit(upload: StatusCode) -> Fake {
    fake_server(json!({"id": "l1", "version": "v2"}), upload)
}

fn fake_server(added: Value, upload: StatusCode) -> Fake {
    let runtime = Runtime::new().unwrap();
    let record = json!({
        "id": "r1", "kind": "document", "project": null,
        "version": {
            "id": "v1", "title": "Restart", "type": "runbook",
            "body": "```sh {step=greet}\necho hello\n```\n"
        }
    });
    let url = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/api/v1/get", post(|| async { Json(record) }))
            .route("/api/v1/add", post(|| async { Json(added) }))
            .route(
                "/api/v1/request_upload",
                post(move || async move { (upload, Json(json!({"message": "no uploads"}))) }),
            )
            .route(
                "/api/v1/edit",
                post(|| async {
                    let refusal = Json(json!({"message": "no edits"}));
                    (StatusCode::INTERNAL_SERVER_ERROR, refusal)
                }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    });
    Fake {
        _runtime: runtime,
        url,
    }
}

#[test]
fn output_that_cannot_be_added_to_a_saved_log_is_reported() {
    let fake = server_that_cannot_edit(StatusCode::SERVICE_UNAVAILABLE);
    let sandbox = Sandbox::logged_in(&fake.url, "ddr_token");

    let outcome = run_interactive(&sandbox, &["runbook", "r1"], "y\n");

    assert_eq!(outcome.code, 1);
    assert_eq!(
        outcome.stderr,
        "dedo: step greet ran and exited 0 and its log was saved, but its output cannot be added to it: no edits\n"
    );
}

#[test]
fn log_whose_answer_cannot_be_read_may_have_been_saved() {
    let fake = fake_server(json!("saved"), StatusCode::OK);
    let sandbox = Sandbox::logged_in(&fake.url, "ddr_token");

    let outcome = run_interactive(&sandbox, &["runbook", "r1"], "y\n");

    assert_eq!(outcome.code, 1);
    assert!(
        outcome.stderr.starts_with(
            "dedo: step greet ran and exited 0, but its log may not have been saved: the server sent an answer that cannot be read"
        ),
        "{}",
        outcome.stderr
    );
}

#[test]
fn refused_upload_warns_and_keeps_the_tail_in_the_log() {
    let Some(server) = server_with(Some(Storage::memory().with_quota(0))) else {
        return;
    };
    let sandbox = server.sandbox();
    let id = runbook(&server, "none", "```sh {step=greet}\necho hello\n```\n");

    let outcome = run_interactive(&sandbox, &["runbook", &id], "y\n");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(
        outcome
            .stderr
            .starts_with("dedo: warning: cannot upload the output of step greet: "),
        "{}",
        outcome.stderr
    );
    let logs = logs(&server, &id);
    assert!(text(&logs[0], "body").ends_with("Output (last 20 KB):\n```\nhello\n```"));
}

#[test]
fn output_over_a_mebibyte_keeps_its_end() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let body = "```bash {step=long}\nyes é | head -n 600000 | tr -d '\\n'\nprintf x\n```\n";
    let id = runbook(&server, "none", body);

    let outcome = run_interactive(&sandbox, &["runbook", &id], "y\n");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .ends_with(&format!("{}x\n", "é".repeat(600_000)))
    );
    let logs = logs(&server, &id);
    let kept = download(&server, &linked(&logs[0], "attached_to")[0]);
    assert!(
        kept == format!("{}x", "é".repeat(524_287)),
        "{} bytes",
        kept.len()
    );
}

#[test]
fn control_characters_in_a_script_are_shown_escaped() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let hidden = "a\u{1b}[2K\rb\u{202e}c\u{2066}d\ttab";
    let body =
        format!("## Wipe\u{202e}\n\n```sh {{step=wipe}}\nprintf '%s' '{hidden}' > bytes\n```\n");
    let id = runbook(&server, "none", &body);
    let broken = add_runbook(
        &server,
        "Broken",
        "none",
        "```python\u{2069} {step=x}\n1\n```\n",
    );

    let outcome = run_interactive(&sandbox, &["runbook", &id], "y\n");
    let listed = sandbox.run(&["runbook", &id, "--list"], "");
    let refused = sandbox.run(&["runbook", &broken, "--list"], "");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "Wipe\\u{202e}\nprintf '%s' 'a\\u{1b}[2K\\u{d}b\\u{202e}c\\u{2066}d\ttab' > bytes\nrun step wipe? [y/N/q] "
    );
    assert_eq!(
        fs::read(sandbox.cwd.join("bytes")).unwrap(),
        hidden.as_bytes()
    );
    assert_eq!(listed.stdout, "wipe  sh  Wipe\\u{202e}\n");
    assert_eq!(refused.code, 1);
    assert_eq!(
        refused.stderr,
        "dedo: step x uses python\\u{2069}; only bash and sh steps can run\n"
    );
}

#[test]
fn end_of_input_stops_the_run() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let id = runbook(&server, "none", TWO_STEPS);

    let outcome = run_interactive(&sandbox, &["runbook", &id], "");

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "Greet\necho hello | tee greeting.txt\nrun step greet? [y/N/q] \n"
    );
    assert!(logs(&server, &id).is_empty());
}

#[derive(Default)]
struct Keyboard {
    queued: RefCell<VecDeque<u8>>,
    after_prompts: RefCell<VecDeque<&'static str>>,
}

impl Keyboard {
    fn typing(ahead: &str, after_prompts: &[&'static str]) -> Self {
        Self {
            queued: RefCell::new(ahead.bytes().collect()),
            after_prompts: RefCell::new(after_prompts.iter().copied().collect()),
        }
    }
}

impl Terminal for Keyboard {
    fn discard_input(&self) -> io::Result<()> {
        self.queued.borrow_mut().clear();
        Ok(())
    }
}

struct Typed<'a> {
    keyboard: &'a Keyboard,
    line: Vec<u8>,
}

impl Read for Typed<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.fill_buf()?.read(buffer)?;
        self.consume(read);
        Ok(read)
    }
}

impl BufRead for Typed<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if !self.line.is_empty() {
            return Ok(&self.line);
        }
        let mut queued = self.keyboard.queued.borrow_mut();
        if queued.is_empty() {
            let typed = self.keyboard.after_prompts.borrow_mut().pop_front();
            queued.extend(typed.unwrap_or_default().bytes());
        }
        let end = queued
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(queued.len(), |newline| newline + 1);
        self.line.extend(queued.drain(..end));
        Ok(&self.line)
    }

    fn consume(&mut self, amount: usize) {
        self.line.drain(..amount);
    }
}

#[test]
fn input_typed_before_the_prompt_does_not_answer_it() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let body = "```sh {step=one}\necho 1 > one\n```\n\n```sh {step=two}\necho 2 > two\n```\n";
    let id = runbook(&server, "none", body);
    let keyboard = Keyboard::typing("y\ny\n", &["y\ny\n", "n\n"]);
    let mut typed = Typed {
        keyboard: &keyboard,
        line: Vec::new(),
    };

    let outcome = sandbox.execute(
        sandbox.store.clone(),
        &["runbook", &id],
        &mut typed,
        Some(&keyboard),
    );

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(sandbox.cwd.join("one").exists());
    assert!(!sandbox.cwd.join("two").exists());
    assert_eq!(titles(&logs(&server, &id)), ["Restart: step one exited 0"]);
}

struct Stuck;

impl Terminal for Stuck {
    fn discard_input(&self) -> io::Result<()> {
        Err(io::Error::other("the terminal is gone"))
    }
}

#[test]
fn input_that_cannot_be_discarded_stops_before_asking() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let id = runbook(&server, "none", TWO_STEPS);

    let outcome = sandbox.execute(
        sandbox.store.clone(),
        &["runbook", &id],
        &mut Cursor::new(b"y\n"),
        Some(&Stuck),
    );

    assert_eq!(outcome.code, 1);
    assert_eq!(
        outcome.stderr,
        "dedo: cannot discard what was typed before the question: the terminal is gone\n"
    );
    assert_eq!(outcome.stdout, "Greet\necho hello | tee greeting.txt\n");
    assert!(logs(&server, &id).is_empty());
}

struct ServerStopsWhileAsked {
    server: Option<Server>,
    answers: Cursor<&'static [u8]>,
}

impl Read for ServerStopsWhileAsked {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.answers.read(buffer)
    }
}

impl BufRead for ServerStopsWhileAsked {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.server.take();
        self.answers.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.answers.consume(amount);
    }
}

#[test]
fn log_that_cannot_be_saved_stops_the_run() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let id = runbook(&server, "none", TWO_STEPS);
    let mut input = ServerStopsWhileAsked {
        server: Some(server),
        answers: Cursor::new(b"y\ny\n"),
    };

    let outcome = sandbox.execute(
        sandbox.store.clone(),
        &["runbook", &id],
        &mut input,
        Some(&Quiet),
    );

    assert_eq!(outcome.code, 1);
    assert!(
        outcome
            .stderr
            .starts_with("dedo: step greet ran and exited 0, but its log cannot be saved: "),
        "{}",
        outcome.stderr
    );
    assert_eq!(
        outcome.stdout,
        "Greet\necho hello | tee greeting.txt\nrun step greet? [y/N/q] hello\n"
    );
}
