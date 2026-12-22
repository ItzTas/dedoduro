mod support;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::net::TcpListener;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::{Outcome, Sandbox, Server, server};
use tokio::runtime::Runtime;

const REMOTE: &str = "git@example.test:org/app.git";
const PLANS: &str = "docs/superpowers/plans/";
const BATCH_BYTES: usize = 4 * 1024 * 1024;

fn repository(root: &Path, remote: &str) {
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(
        root.join(".git/config"),
        format!("[remote \"origin\"]\n\turl = {remote}\n"),
    )
    .unwrap();
}

fn write(root: &Path, file: &str, body: impl AsRef<[u8]>) -> PathBuf {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, body).unwrap();
    path
}

fn plan(root: &Path, name: &str, body: &str) -> PathBuf {
    write(root, &format!("{PLANS}{name}"), body)
}

fn project(server: &Server, title: &str, remote: &str) {
    server.post(
        "/api/v1/add",
        json!({"kind": "project", "title": title, "refs": [{"kind": "git", "value": remote}]}),
    );
}

fn diary() -> Option<(Server, Sandbox)> {
    let server = server()?;
    project(&server, "app", REMOTE);
    let sandbox = server.sandbox();
    repository(&sandbox.cwd, REMOTE);
    Some((server, sandbox))
}

fn documents(server: &Server) -> Vec<Value> {
    let pulled = server.post("/api/v1/sync/pull", json!({"git_remote": REMOTE}));
    pulled["documents"].as_array().unwrap().clone()
}

fn names(server: &Server) -> Vec<String> {
    documents(server)
        .iter()
        .map(|document| document["name"].as_str().unwrap().to_owned())
        .collect()
}

fn document(server: &Server, name: &str) -> Value {
    documents(server)
        .into_iter()
        .find(|document| document["name"] == name)
        .unwrap_or_else(|| panic!("no document named {name}"))
}

fn status(server: &Server, record: &Value) -> Value {
    server.post("/api/v1/get", json!({"id": record}))["version"]["status"].clone()
}

fn pending(sandbox: &Sandbox) -> Vec<String> {
    let Ok(text) = fs::read_to_string(sandbox.dirs.state.join("sync/pending.json")) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap()
}

fn manifest_files(sandbox: &Sandbox) -> Vec<String> {
    let manifests: Vec<Value> = fs::read_dir(sandbox.dirs.state.join("sync"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension() == Some(OsStr::new("json")))
        .filter(|path| path.file_name() != Some(OsStr::new("pending.json")))
        .map(|path| serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap())
        .collect();
    assert_eq!(manifests.len(), 1);
    manifests[0]["files"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(format!("{name}-input.jsonl"));
    let text = fs::read_to_string(path).unwrap();
    serde_json::from_str(text.lines().next().unwrap()).unwrap()
}

fn stop(sandbox: &Sandbox, cwd: &Path) -> Outcome {
    let mut input = fixture("stop");
    input["cwd"] = json!(cwd.to_str().unwrap());
    input["stop_hook_active"] = json!(false);
    let outcome = sandbox.run(&["hook", "claude-code", "stop"], &input.to_string());
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    outcome
}

fn edited(sandbox: &Sandbox, file: &Path) -> Outcome {
    let mut input = fixture("post-tool-use");
    input["cwd"] = json!(sandbox.cwd.to_str().unwrap());
    input["tool_input"]["file_path"] = json!(file.to_str().unwrap());
    let outcome = sandbox.run(
        &["hook", "claude-code", "post-tool-use"],
        &input.to_string(),
    );
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    outcome
}

fn sync(sandbox: &Sandbox) -> String {
    let outcome = sandbox.run(&["sync"], "");
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    outcome.stdout
}

fn counts(added: u32, updated: u32, unchanged: u32, moved: u32, obsolete: u32) -> String {
    format!(
        "{added} added, {updated} updated, {unchanged} unchanged, {moved} moved, {obsolete} obsolete, 0 frozen\n"
    )
}

fn refused_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

enum Answer {
    Reply(StatusCode, Value),
    Hang,
}

type Answering = dyn Fn(usize, &Value) -> Answer + Send + Sync;

#[derive(Clone)]
struct FakeState {
    requests: Arc<Mutex<Vec<Value>>>,
    answer: Arc<Answering>,
}

struct Fake {
    _runtime: Runtime,
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn synced(
    State(state): State<FakeState>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let index = {
        let mut requests = state.requests.lock().unwrap();
        requests.push(body.clone());
        requests.len() - 1
    };
    match (state.answer)(index, &body) {
        Answer::Reply(status, value) => (status, Json(value)),
        Answer::Hang => std::future::pending().await,
    }
}

fn accepted(body: &Value) -> Answer {
    let outcomes: Vec<Value> = body["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| {
            json!({"path": change["path"], "name": change["name"], "record": null, "result": "added", "redacted": []})
        })
        .collect();
    Answer::Reply(StatusCode::OK, json!({"outcomes": outcomes}))
}

fn fake(answer: impl Fn(usize, &Value) -> Answer + Send + Sync + 'static) -> Fake {
    let runtime = Runtime::new().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let state = FakeState {
        requests: requests.clone(),
        answer: Arc::new(answer),
    };
    let url = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/api/v1/sync", post(synced))
            .route(
                "/api/v1/session/{session}/handoff",
                get(|| async { Json(json!({"needs_handoff": true})) }),
            )
            .layer(axum::extract::DefaultBodyLimit::max(2 * BATCH_BYTES))
            .with_state(state);
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    });
    Fake {
        _runtime: runtime,
        url,
        requests,
    }
}

impl Fake {
    fn sandbox(&self) -> Sandbox {
        let sandbox = Sandbox::logged_in(&self.url, "ddr_token");
        repository(&sandbox.cwd, REMOTE);
        sandbox
    }

    fn batches(&self) -> Vec<Vec<Value>> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|body| body["changes"].as_array().unwrap().clone())
            .collect()
    }
}

#[test]
fn sync_command_imports_every_file() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# A");
    plan(&sandbox.cwd, "b.md", "# B");
    write(&sandbox.cwd, "docs/superpowers/specs/c.md", "# C");
    write(
        &sandbox.cwd,
        "docs/superpowers/specs/notes.txt",
        "not synced",
    );
    write(&sandbox.cwd, "docs/other.md", "not synced");

    assert_eq!(sync(&sandbox), counts(3, 0, 0, 0, 0));
    assert_eq!(names(&server), ["a.md", "b.md", "c.md"]);
    assert_eq!(sync(&sandbox), "nothing to send\n");

    plan(&sandbox.cwd, "a.md", "# A, again");
    let source = sandbox.cwd.join("src");
    fs::create_dir_all(&source).unwrap();
    let outcome = sandbox.run(&["sync", "src"], "");

    assert_eq!(outcome.stdout, counts(0, 1, 0, 0, 0), "{}", outcome.stderr);
    assert_eq!(document(&server, "a.md")["body"], "# A, again");
}

#[test]
fn sync_command_refuses_a_folder_without_specs_or_plans() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");

    let outside = sandbox.run(&["sync"], "");
    repository(&sandbox.cwd, REMOTE);
    let empty = sandbox.run(&["sync"], "");

    assert_eq!(outside.code, 1);
    assert!(
        outside.stderr.contains("no git repository"),
        "{}",
        outside.stderr
    );
    assert_eq!(empty.code, 1);
    assert!(
        empty.stderr.contains("has no docs/superpowers/"),
        "{}",
        empty.stderr
    );
}

#[test]
fn stop_hook_syncs_the_session_folder_repository() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# A");
    let source = sandbox.cwd.join("src");
    fs::create_dir_all(&source).unwrap();

    let outcome = stop(&sandbox, &source);

    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr, "");
    assert_eq!(names(&server), ["a.md"]);
    assert!(pending(&sandbox).is_empty());
}

#[test]
fn stop_hook_sends_files_marked_by_post_tool_use_in_another_repo() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let other = sandbox.dirs.home.join("other");
    repository(&other, REMOTE);
    let file = plan(&other, "a.md", "# A");

    edited(&sandbox, &file);
    assert_eq!(pending(&sandbox), [other.to_str().unwrap()]);
    let outcome = stop(&sandbox, &sandbox.dirs.home);

    assert_eq!(outcome.stderr, "");
    assert_eq!(names(&server), ["a.md"]);
    assert!(pending(&sandbox).is_empty());
}

#[test]
fn offline_changes_are_sent_on_a_later_stop() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# A");
    sandbox.configure(&refused_server(), &server.token, "");

    let offline = stop(&sandbox, &sandbox.cwd);

    assert_eq!(offline.stdout, "");
    assert_eq!(pending(&sandbox), [sandbox.cwd.to_str().unwrap()]);

    sandbox.configure(&server.url, &server.token, "");
    stop(&sandbox, &sandbox.dirs.home);

    assert_eq!(names(&server), ["a.md"]);
    assert!(pending(&sandbox).is_empty());
}

#[test]
fn deleted_file_marks_document_obsolete() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let file = plan(&sandbox.cwd, "a.md", "# A");
    plan(&sandbox.cwd, "b.md", "# B");
    sync(&sandbox);
    let record = document(&server, "a.md")["record"].clone();
    fs::remove_file(file).unwrap();

    assert_eq!(sync(&sandbox), counts(0, 0, 0, 0, 1));
    assert_eq!(status(&server, &record), "obsolete");
    assert_eq!(sync(&sandbox), "nothing to send\n");
}

#[test]
fn moved_file_keeps_its_record() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let file = plan(&sandbox.cwd, "a.md", "# A");
    sync(&sandbox);
    let record = document(&server, "a.md")["record"].clone();
    fs::rename(&file, file.with_file_name("b.md")).unwrap();

    assert_eq!(sync(&sandbox), counts(0, 0, 0, 1, 0));
    assert_eq!(document(&server, "b.md")["record"], record);
    assert_eq!(manifest_files(&sandbox), [format!("{PLANS}b.md")]);
}

#[test]
fn move_across_more_than_a_hundred_changes_keeps_its_record() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let file = plan(&sandbox.cwd, "a.md", "# moved");
    sync(&sandbox);
    let record = document(&server, "a.md")["record"].clone();
    for index in 0..120 {
        plan(
            &sandbox.cwd,
            &format!("m-{index:03}.md"),
            &format!("# {index}"),
        );
    }
    fs::rename(&file, file.with_file_name("z.md")).unwrap();

    assert_eq!(sync(&sandbox), counts(120, 0, 0, 1, 0));
    assert_eq!(document(&server, "z.md")["record"], record);
}

#[test]
fn frozen_document_is_not_retried() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# A");
    sync(&sandbox);
    let record = document(&server, "a.md")["record"].clone();
    server.post("/api/v1/set", json!({"id": record, "frozen": true}));
    server.advance(60);
    plan(&sandbox.cwd, "a.md", "# A, edited");

    let first = stop(&sandbox, &sandbox.cwd);
    let second = stop(&sandbox, &sandbox.cwd);

    assert!(
        first.stderr.contains(&format!(
            "{PLANS}a.md: the diary's copy is frozen; this change was not saved"
        )),
        "{}",
        first.stderr
    );
    assert_eq!(second.stderr, "");
    assert!(pending(&sandbox).is_empty());
    assert_eq!(document(&server, "a.md")["body"], "# A");
}

#[test]
fn repository_without_project_is_dropped_from_pending() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("other", "~/elsewhere");
    repository(&sandbox.cwd, REMOTE);
    let file = plan(&sandbox.cwd, "a.md", "# A");

    let unmarked = stop(&sandbox, &sandbox.cwd);
    edited(&sandbox, &file);
    let marked = stop(&sandbox, &sandbox.cwd);
    let command = sandbox.run(&["sync"], "");

    assert_eq!(unmarked.stderr, "");
    assert_eq!(
        marked.stderr,
        format!(
            "dedo hook: no project for {}; run dedo sync there once it has one\n",
            sandbox.cwd.display()
        )
    );
    assert!(pending(&sandbox).is_empty());
    assert_eq!(command.code, 1);
    assert!(command.stderr.contains("no project"), "{}", command.stderr);
}

#[test]
fn repository_never_synced_is_asked_about_before_anything_is_uploaded() {
    let fake = fake(|_, _| {
        Answer::Reply(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"message": "no project for cwd ~/work"}),
        )
    });
    let sandbox = fake.sandbox();
    plan(&sandbox.cwd, "a.md", "# A");

    stop(&sandbox, &sandbox.cwd);

    assert_eq!(fake.batches(), [Vec::<Value>::new()]);
}

#[test]
fn batches_stay_within_the_limits_once_encoded() {
    let fake = fake(|_, body| accepted(body));
    let sandbox = fake.sandbox();
    let escaped = "\u{1}".repeat(400_000);
    for name in ["a.md", "b.md", "c.md"] {
        plan(&sandbox.cwd, name, &escaped);
    }
    for index in 0..150 {
        plan(&sandbox.cwd, &format!("m-{index:03}.md"), "# small");
    }

    assert_eq!(sync(&sandbox), counts(153, 0, 0, 0, 0));

    let batches = fake.batches();
    for batch in &batches {
        assert!(batch.len() <= 100);
        assert!(serde_json::to_string(batch).unwrap().len() <= BATCH_BYTES);
    }
    let sizes: Vec<usize> = batches.iter().map(Vec::len).collect();
    assert_eq!(sizes, [0, 1, 1, 100, 51]);
}

#[test]
fn stop_keeps_what_was_confirmed_when_the_time_runs_out() {
    let fake = fake(|index, body| match index {
        0 | 1 => accepted(body),
        _ => Answer::Hang,
    });
    let sandbox = fake.sandbox();
    for index in 0..101 {
        plan(&sandbox.cwd, &format!("m-{index:03}.md"), "# small");
    }

    let started = Instant::now();
    let outcome = stop(&sandbox, &sandbox.cwd);

    assert!(started.elapsed() < Duration::from_secs(8));
    assert_eq!(manifest_files(&sandbox).len(), 100);
    assert_eq!(pending(&sandbox), [sandbox.cwd.to_str().unwrap()]);
    assert!(outcome.stdout.contains("block"), "{}", outcome.stdout);
}

#[test]
fn mark_made_during_the_send_survives() {
    let written = Arc::new(Mutex::new(None::<PathBuf>));
    let during = written.clone();
    let fake = fake(move |_, body| {
        if let Some(file) = during.lock().unwrap().take() {
            fs::write(file, "# written during the send").unwrap();
        }
        accepted(body)
    });
    let sandbox = fake.sandbox();
    let file = plan(&sandbox.cwd, "a.md", "# A");
    *written.lock().unwrap() = Some(file.with_file_name("b.md"));
    edited(&sandbox, &file);

    stop(&sandbox, &sandbox.cwd);

    assert_eq!(pending(&sandbox), [sandbox.cwd.to_str().unwrap()]);
    assert_eq!(manifest_files(&sandbox), [format!("{PLANS}a.md")]);

    stop(&sandbox, &sandbox.cwd);

    assert!(pending(&sandbox).is_empty());
}

#[test]
fn refused_file_is_reported_and_does_not_stay_pending() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let file = plan(&sandbox.cwd, ".hidden.md", "# secret words");
    edited(&sandbox, &file);

    let outcome = stop(&sandbox, &sandbox.cwd);

    assert!(
        outcome.stderr.contains(&format!("{PLANS}.hidden.md: ")),
        "{}",
        outcome.stderr
    );
    assert!(!outcome.stderr.contains("secret words"));
    assert!(pending(&sandbox).is_empty());
    assert!(manifest_files(&sandbox).is_empty());
    assert!(names(&server).is_empty());
}

#[test]
fn missing_folder_sends_no_deletion() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let file = plan(&sandbox.cwd, "a.md", "# A");
    sync(&sandbox);
    edited(&sandbox, &file);
    fs::remove_dir_all(sandbox.cwd.join("docs")).unwrap();

    let outcome = stop(&sandbox, &sandbox.cwd);

    assert_eq!(outcome.stderr, "");
    assert!(pending(&sandbox).is_empty());
    assert_eq!(names(&server), ["a.md"]);
}

#[test]
fn unreadable_folder_sends_no_deletion() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# A");
    let spec = write(&sandbox.cwd, "docs/superpowers/specs/b.md", "# B");
    sync(&sandbox);
    fs::remove_file(sandbox.cwd.join(format!("{PLANS}a.md"))).unwrap();
    let specs = spec.parent().unwrap();
    fs::set_permissions(specs, fs::Permissions::from_mode(0o000)).unwrap();

    let output = sync(&sandbox);

    fs::set_permissions(specs, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        output,
        "nothing to send\ndocs/superpowers/specs: cannot be read\n"
    );
    assert_eq!(names(&server), ["a.md", "b.md"]);
}

#[test]
fn files_over_a_mebibyte_and_non_utf8_are_skipped() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# A");
    plan(&sandbox.cwd, "big.md", &"x".repeat(1024 * 1024 + 1));
    write(&sandbox.cwd, &format!("{PLANS}latin.md"), [0xff, 0xfe]);
    let odd = sandbox
        .cwd
        .join(PLANS)
        .join(OsStr::from_bytes(b"odd-\xff.md"));
    fs::write(odd, "# odd").unwrap();

    let output = sync(&sandbox);

    assert_eq!(
        output,
        format!(
            "{}{PLANS}big.md: over 1 MiB\n{PLANS}latin.md: not utf-8\n{PLANS}odd-\u{fffd}.md: path is not utf-8\n",
            counts(1, 0, 0, 0, 0)
        )
    );
    assert_eq!(names(&server), ["a.md"]);
}

#[test]
fn skipped_file_is_not_counted_as_deleted() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let text = plan(&sandbox.cwd, "a.md", "# A");
    let linked = plan(&sandbox.cwd, "b.md", "# B");
    sync(&sandbox);
    fs::write(&text, [0xff]).unwrap();
    fs::remove_file(&linked).unwrap();
    symlink(sandbox.dirs.home.join("elsewhere.md"), &linked).unwrap();

    let output = sync(&sandbox);

    assert_eq!(
        output,
        format!("nothing to send\n{PLANS}a.md: not utf-8\n{PLANS}b.md: a symbolic link\n")
    );
    assert_eq!(names(&server), ["a.md", "b.md"]);
}

#[test]
fn post_tool_use_ignores_paths_outside_docs_superpowers() {
    let sandbox = Sandbox::new();
    repository(&sandbox.cwd, REMOTE);
    let outside = [
        sandbox.cwd.join("src/a.md"),
        sandbox.cwd.join("docs/superpowers"),
        sandbox.cwd.join("docs/superpowers-old/a.md"),
        sandbox.cwd.join("docs/superpowers/../a.md"),
        sandbox.dirs.home.join("loose/docs/superpowers/a.md"),
    ];
    for file in &outside {
        edited(&sandbox, file);
    }
    assert!(pending(&sandbox).is_empty());

    edited(
        &sandbox,
        &sandbox.cwd.join("src/.././docs/superpowers/plans/a.md"),
    );

    assert_eq!(pending(&sandbox), [sandbox.cwd.to_str().unwrap()]);
}

#[test]
fn post_tool_use_gives_up_on_a_held_lock() {
    let sandbox = Sandbox::new();
    repository(&sandbox.cwd, REMOTE);
    fs::create_dir_all(sandbox.dirs.state.join("sync")).unwrap();
    let lock = File::create(sandbox.dirs.state.join("sync/pending.lock")).unwrap();
    lock.lock().unwrap();

    let started = Instant::now();
    let outcome = edited(&sandbox, &sandbox.cwd.join(format!("{PLANS}a.md")));

    assert!(started.elapsed() < Duration::from_secs(4));
    assert!(
        outcome.stderr.starts_with("dedo hook: "),
        "{}",
        outcome.stderr
    );
}
