#[path = "support/repository.rs"]
mod repository;
mod support;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use repository::{fixture, refused_server, repository};
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::fs::{self, File};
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

fn stop(sandbox: &Sandbox, cwd: &Path) -> Outcome {
    let mut input = fixture("stop", Some(false));
    input["cwd"] = json!(cwd.to_str().unwrap());
    let outcome = sandbox.run(&["hook", "claude-code", "stop"], &input.to_string());
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    outcome
}

fn told(outcome: &Outcome) -> String {
    if outcome.stdout.is_empty() {
        return String::new();
    }
    let value: Value = serde_json::from_str(&outcome.stdout).unwrap();
    value["systemMessage"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn edited(sandbox: &Sandbox, file: &Path) -> Outcome {
    let mut input = fixture("post-tool-use", None);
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

fn not_synced(root: &Path, message: &str) -> String {
    format!(
        "dedoduro: specs and plans not synced: {message}. Run dedo sync in {} once that is solved",
        root.display()
    )
}

fn counts(added: u32, updated: u32, unchanged: u32, moved: u32, obsolete: u32) -> String {
    format!(
        "{added} added, {updated} updated, {unchanged} unchanged, {moved} moved, {obsolete} obsolete, 0 frozen\n"
    )
}

enum Answer {
    Reply(StatusCode, Value),
    Hang,
    Forward {
        url: String,
        token: String,
        body: Value,
    },
}

fn forwarded(url: &str, token: &str, body: &Value) -> Answer {
    Answer::Forward {
        url: format!("{url}/api/v1/sync"),
        token: token.to_owned(),
        body: body.clone(),
    }
}

fn relay(url: String, token: String, body: Value) -> (StatusCode, Value) {
    let answer = reqwest::blocking::Client::new()
        .post(url)
        .bearer_auth(token)
        .json(&body)
        .send()
        .unwrap();
    let status = StatusCode::from_u16(answer.status().as_u16()).unwrap();
    (
        status,
        serde_json::from_str(&answer.text().unwrap()).unwrap(),
    )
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
        Answer::Forward { url, token, body } => {
            let relayed = tokio::task::spawn_blocking(move || relay(url, token, body));
            let (status, value) = relayed.await.unwrap();
            (status, Json(value))
        }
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
            .route("/api/v1/sync/pull", post(synced))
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

fn clone_of(sandbox: &Sandbox, name: &str) -> PathBuf {
    let clone = sandbox.dirs.home.join(name);
    repository(&clone, REMOTE);
    clone
}

fn linked_worktree(sandbox: &Sandbox, name: &str, gitdir: &str) -> PathBuf {
    let gitdir = sandbox.cwd.join(".git").join(gitdir);
    fs::create_dir_all(&gitdir).unwrap();
    if gitdir.parent().unwrap().ends_with("worktrees") {
        fs::write(gitdir.join("commondir"), "../..\n").unwrap();
    }
    let tree = sandbox.dirs.home.join(name);
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
    tree
}

#[test]
fn second_clone_keeps_the_newer_document_until_its_file_changes() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# newer");
    stop(&sandbox, &sandbox.cwd);
    let clone = clone_of(&sandbox, "clone");
    plan(&clone, "a.md", "# older");
    plan(&clone, "b.md", "# only here");

    let first = stop(&sandbox, &clone);
    let second = stop(&sandbox, &clone);

    assert_eq!(
        told(&first),
        format!(
            "dedoduro: {PLANS}a.md: the diary has another version; run dedo sync to send this one"
        )
    );
    assert_eq!(second.stdout, "");
    assert_eq!(document(&server, "a.md")["body"], "# newer");
    assert_eq!(document(&server, "b.md")["body"], "# only here");
    assert!(pending(&sandbox).is_empty());

    plan(&clone, "a.md", "# edited in the clone");
    stop(&sandbox, &clone);

    assert_eq!(document(&server, "a.md")["body"], "# edited in the clone");
}

#[test]
fn sync_command_sends_a_held_file() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# newer");
    stop(&sandbox, &sandbox.cwd);
    let clone = clone_of(&sandbox, "clone");
    plan(&clone, "a.md", "# older");
    stop(&sandbox, &clone);

    let output = sandbox.run(&["sync", clone.to_str().unwrap()], "");

    assert_eq!(output.stdout, counts(0, 1, 0, 0, 0), "{}", output.stderr);
    assert_eq!(document(&server, "a.md")["body"], "# older");
}

#[test]
fn linked_worktree_adds_new_files_and_marks_nothing_obsolete() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let tree = linked_worktree(&sandbox, "tree", "worktrees/tree");
    let file = plan(&tree, "a.md", "# A");
    stop(&sandbox, &tree);
    fs::remove_file(file).unwrap();
    plan(&tree, "b.md", "# B");

    stop(&sandbox, &tree);

    assert_eq!(names(&server), ["a.md", "b.md"]);
}

#[test]
fn submodule_marks_a_removed_file_obsolete() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let module = linked_worktree(&sandbox, "module", "modules/module");
    fs::write(
        sandbox.cwd.join(".git/modules/module/config"),
        format!("[remote \"origin\"]\n\turl = {REMOTE}\n"),
    )
    .unwrap();
    let file = plan(&module, "a.md", "# A");
    stop(&sandbox, &module);
    fs::remove_file(file).unwrap();

    stop(&sandbox, &module);

    assert!(names(&server).is_empty());
}

fn frozen_then_broken(body: &Value, index: usize) -> Answer {
    match index {
        0 => accepted(body),
        1 => {
            let outcomes: Vec<Value> = body["changes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|change| {
                    json!({"path": change["path"], "name": change["name"], "record": null, "result": "frozen", "redacted": []})
                })
                .collect();
            Answer::Reply(StatusCode::OK, json!({"outcomes": outcomes}))
        }
        _ => Answer::Reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"message": "broken"}),
        ),
    }
}

#[test]
fn stop_tells_what_was_confirmed_when_a_later_batch_fails() {
    let fake = fake(|index, body| frozen_then_broken(body, index));
    let sandbox = fake.sandbox();
    for index in 0..101 {
        plan(&sandbox.cwd, &format!("m-{index:03}.md"), "# small");
    }

    let outcome = stop(&sandbox, &sandbox.cwd);

    let value: Value = serde_json::from_str(&outcome.stdout).unwrap();
    assert_eq!(value["decision"], "block");
    let message = told(&outcome);
    assert_eq!(message.lines().count(), 100, "{message}");
    assert!(
        outcome.stderr.contains("cannot sync") && outcome.stderr.contains("broken"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn sync_command_prints_what_was_confirmed_when_a_later_batch_fails() {
    let fake = fake(|index, body| frozen_then_broken(body, index));
    let sandbox = fake.sandbox();
    for index in 0..101 {
        plan(&sandbox.cwd, &format!("m-{index:03}.md"), "# small");
    }

    let outcome = sandbox.run(&["sync"], "");

    assert_eq!(outcome.code, 1);
    assert!(
        outcome
            .stdout
            .starts_with("0 added, 0 updated, 0 unchanged, 0 moved, 0 obsolete, 100 frozen\n"),
        "{}",
        outcome.stdout
    );
    assert!(outcome.stderr.contains("broken"), "{}", outcome.stderr);
}

#[test]
fn file_rewritten_during_its_send_is_sent_again() {
    let target = Arc::new(Mutex::new(None::<PathBuf>));
    let during = target.clone();
    let fake = fake(move |index, body| {
        if index == 1 {
            let file = during.lock().unwrap().clone().unwrap();
            fs::write(file, "# rewritten").unwrap();
        }
        accepted(body)
    });
    let sandbox = fake.sandbox();
    let file = plan(&sandbox.cwd, "a.md", "# first");
    *target.lock().unwrap() = Some(file);

    stop(&sandbox, &sandbox.cwd);

    assert_eq!(pending(&sandbox), [sandbox.cwd.to_str().unwrap()]);

    stop(&sandbox, &sandbox.cwd);

    let batches = fake.batches();
    assert_eq!(batches.last().unwrap()[0]["body"], "# rewritten");
    assert!(pending(&sandbox).is_empty());
}

fn held_lock(sandbox: &Sandbox) -> File {
    let lock = File::create(sandbox.dirs.state.join("sync/pending.lock")).unwrap();
    lock.lock().unwrap();
    lock
}

#[test]
fn stop_leaves_a_repository_pending_while_the_list_is_locked() {
    let fake = fake(|_, body| accepted(body));
    let sandbox = fake.sandbox();
    let file = plan(&sandbox.cwd, "a.md", "# A");
    edited(&sandbox, &file);
    let lock = held_lock(&sandbox);

    let outcome = stop(&sandbox, &sandbox.cwd);

    drop(lock);
    assert_eq!(pending(&sandbox), [sandbox.cwd.to_str().unwrap()]);
    let message = told(&outcome);
    assert!(
        message.contains("cannot update the pending list"),
        "{message}"
    );
}

#[test]
fn repository_without_project_stays_pending_while_the_list_is_locked() {
    let fake = fake(|_, _| {
        Answer::Reply(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"message": "no project"}),
        )
    });
    let sandbox = fake.sandbox();
    let file = plan(&sandbox.cwd, "a.md", "# A");
    edited(&sandbox, &file);
    let lock = held_lock(&sandbox);

    let outcome = stop(&sandbox, &sandbox.cwd);

    drop(lock);
    assert_eq!(pending(&sandbox), [sandbox.cwd.to_str().unwrap()]);
    let message = told(&outcome);
    assert!(
        message.contains("not synced: no project.")
            && message.contains("cannot update the pending list"),
        "{message}"
    );
}

#[test]
fn stop_gives_up_on_a_server_that_does_not_accept_connections() {
    let runtime = Runtime::new().unwrap();
    let (_listener, _queued, url) = runtime.block_on(async {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(0).unwrap();
        let address = listener.local_addr().unwrap();
        let queued = tokio::net::TcpStream::connect(address).await.unwrap();
        (listener, queued, format!("http://{address}"))
    });
    let sandbox = Sandbox::logged_in(&url, "ddr_token");
    repository(&sandbox.cwd, REMOTE);
    plan(&sandbox.cwd, "a.md", "# A");

    let started = Instant::now();
    let outcome = stop(&sandbox, &sandbox.cwd);

    assert!(started.elapsed() < Duration::from_millis(5500));
    assert_eq!(outcome.stdout, "");
    assert_eq!(pending(&sandbox), [sandbox.cwd.to_str().unwrap()]);
}

#[test]
fn unreadable_folder_keeps_a_marked_repository_pending() {
    let fake = fake(|_, body| accepted(body));
    let sandbox = fake.sandbox();
    let spec = write(&sandbox.cwd, "docs/superpowers/specs/b.md", "# B");
    edited(&sandbox, &spec);
    let specs = spec.parent().unwrap();
    fs::set_permissions(specs, fs::Permissions::from_mode(0o000)).unwrap();

    let outcome = stop(&sandbox, &sandbox.cwd);

    fs::set_permissions(specs, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(pending(&sandbox), [sandbox.cwd.to_str().unwrap()]);
    assert_eq!(
        told(&outcome),
        "dedoduro: docs/superpowers/specs: cannot be read"
    );
}

#[test]
fn stop_tells_which_files_of_a_marked_repository_were_skipped() {
    let fake = fake(|_, body| accepted(body));
    let sandbox = fake.sandbox();
    let file = write(&sandbox.cwd, &format!("{PLANS}latin.md"), [0xff]);

    let unmarked = stop(&sandbox, &sandbox.cwd);
    edited(&sandbox, &file);
    let marked = stop(&sandbox, &sandbox.cwd);

    assert_eq!(told(&unmarked), "");
    assert_eq!(
        told(&marked),
        format!("dedoduro: {PLANS}latin.md: not utf-8")
    );
    assert!(pending(&sandbox).is_empty());
}

#[test]
fn sync_command_reports_a_linked_folder() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");
    repository(&sandbox.cwd, REMOTE);
    fs::create_dir_all(sandbox.cwd.join("docs")).unwrap();
    symlink(&sandbox.dirs.home, sandbox.cwd.join("docs/superpowers")).unwrap();

    let outcome = sandbox.run(&["sync"], "");

    assert_eq!(outcome.code, 1);
    assert!(
        outcome
            .stderr
            .contains("docs/superpowers is a symbolic link"),
        "{}",
        outcome.stderr
    );
}

fn manifest_of(sandbox: &Sandbox, root: &Path) -> Value {
    fs::read_dir(sandbox.dirs.state.join("sync"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension() == Some(OsStr::new("json")))
        .filter_map(|path| serde_json::from_str::<Value>(&fs::read_to_string(path).unwrap()).ok())
        .find(|manifest| manifest["root"] == root.to_str().unwrap())
        .unwrap()
}

fn kept(file: &str) -> String {
    format!(
        "dedoduro: {PLANS}{file}: the diary has another version; run dedo sync to send this one"
    )
}

#[test]
fn interrupted_first_sync_sends_edits_and_keeps_the_text_of_unsent_files() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let padding = "\u{1}".repeat(400_000);
    let newer = format!("# newer{padding}");
    plan(&sandbox.cwd, "a.md", &newer);
    plan(&sandbox.cwd, "b.md", &newer);
    sync(&sandbox);
    let clone = clone_of(&sandbox, "clone");
    plan(&clone, "a.md", &newer);
    plan(&clone, "b.md", &format!("# older{padding}"));
    let (url, token) = (server.url.clone(), server.token.clone());
    let flaky = fake(move |index, body| match index {
        2 => Answer::Reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"message": "broken"}),
        ),
        _ => forwarded(&url, &token, body),
    });
    sandbox.configure(&flaky.url, &server.token, "");
    stop(&sandbox, &clone);
    plan(&clone, "a.md", "# edited in the clone");

    let outcome = stop(&sandbox, &clone);

    assert_eq!(told(&outcome).lines().last(), Some(kept("b.md").as_str()));
    assert_eq!(told(&outcome).matches("a.md").count(), 0);
    assert_eq!(document(&server, "a.md")["body"], "# edited in the clone");
    assert_eq!(document(&server, "b.md")["body"], newer);
}

#[test]
fn older_file_appearing_in_a_synced_folder_is_kept() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# newer");
    stop(&sandbox, &sandbox.cwd);
    let clone = clone_of(&sandbox, "clone");
    plan(&clone, "b.md", "# B");
    stop(&sandbox, &clone);
    plan(&clone, "a.md", "# older");

    let first = stop(&sandbox, &clone);
    let second = stop(&sandbox, &clone);

    assert_eq!(told(&first), kept("a.md"));
    assert_eq!(second.stdout, "");
    assert_eq!(document(&server, "a.md")["body"], "# newer");
}

#[test]
fn recreated_file_makes_its_document_current_again() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let same = plan(&sandbox.cwd, "a.md", "# A");
    let other = plan(&sandbox.cwd, "b.md", "# B");
    plan(&sandbox.cwd, "c.md", "# C");
    stop(&sandbox, &sandbox.cwd);
    fs::remove_file(same).unwrap();
    fs::remove_file(other).unwrap();
    stop(&sandbox, &sandbox.cwd);
    assert_eq!(names(&server), ["c.md"]);
    plan(&sandbox.cwd, "a.md", "# A");
    plan(&sandbox.cwd, "b.md", "# B, rewritten");

    let outcome = stop(&sandbox, &sandbox.cwd);

    assert_eq!(outcome.stdout, "");
    assert_eq!(names(&server), ["a.md", "b.md", "c.md"]);
    assert_eq!(document(&server, "b.md")["body"], "# B, rewritten");
}

#[test]
fn file_recreated_after_all_were_deleted_makes_its_document_current_again() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let file = plan(&sandbox.cwd, "a.md", "# A");
    stop(&sandbox, &sandbox.cwd);
    fs::remove_file(file).unwrap();
    stop(&sandbox, &sandbox.cwd);
    assert!(names(&server).is_empty());
    plan(&sandbox.cwd, "a.md", "# A, rewritten");

    let outcome = stop(&sandbox, &sandbox.cwd);

    assert_eq!(outcome.stdout, "");
    assert_eq!(document(&server, "a.md")["body"], "# A, rewritten");
}

fn refusing(body: &Value) -> Answer {
    let outcomes: Vec<Value> = body["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| {
            json!({"path": change["path"], "name": change["name"], "record": null, "result": "refused", "reason": "not wanted", "redacted": []})
        })
        .collect();
    Answer::Reply(StatusCode::OK, json!({"outcomes": outcomes}))
}

#[test]
fn refused_file_is_posted_once_until_the_command_tries_it_again() {
    let fake = fake(|_, body| refusing(body));
    let sandbox = fake.sandbox();
    plan(&sandbox.cwd, "a.md", "# A");

    let first = stop(&sandbox, &sandbox.cwd);
    let posted = fake.batches().len();
    let second = stop(&sandbox, &sandbox.cwd);

    assert!(
        told(&first).contains("a.md: not wanted"),
        "{}",
        first.stdout
    );
    assert!(!told(&second).contains("not wanted"), "{}", second.stdout);
    assert_eq!(fake.batches().len(), posted);

    let output = sync(&sandbox);

    assert!(output.contains("a.md: not wanted"), "{output}");
    assert_eq!(fake.batches().last().unwrap()[0]["name"], "a.md");
}

#[test]
fn held_file_that_is_deleted_sends_nothing_and_is_forgotten() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# newer");
    stop(&sandbox, &sandbox.cwd);
    let clone = clone_of(&sandbox, "clone");
    let file = plan(&clone, "a.md", "# older");
    stop(&sandbox, &clone);
    fs::remove_file(file).unwrap();

    let outcome = stop(&sandbox, &clone);

    assert_eq!(outcome.stdout, "");
    assert_eq!(manifest_of(&sandbox, &clone)["held"], json!({}));
    assert_eq!(document(&server, "a.md")["body"], "# newer");
}

#[test]
fn skipped_file_is_named_once_the_send_succeeds() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let file = plan(&sandbox.cwd, "a.md", "# A");
    write(&sandbox.cwd, &format!("{PLANS}latin.md"), [0xff]);
    edited(&sandbox, &file);
    sandbox.configure(&refused_server(), &server.token, "");

    let offline = stop(&sandbox, &sandbox.cwd);
    sandbox.configure(&server.url, &server.token, "");
    let online = stop(&sandbox, &sandbox.cwd);
    let later = stop(&sandbox, &sandbox.cwd);

    assert_eq!(told(&offline), "");
    assert_eq!(
        told(&online),
        format!("dedoduro: {PLANS}latin.md: not utf-8")
    );
    assert_eq!(told(&later), "");
}

#[test]
fn warning_about_another_repository_names_it() {
    let fake = fake(|_, body| accepted(body));
    let sandbox = fake.sandbox();
    let other = clone_of(&sandbox, "other");
    let file = write(&other, &format!("{PLANS}latin.md"), [0xff]);
    edited(&sandbox, &file);

    let outcome = stop(&sandbox, &sandbox.cwd);

    assert_eq!(
        told(&outcome),
        format!("dedoduro: ~/other: {PLANS}latin.md: not utf-8")
    );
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

    assert_eq!(
        told(&first),
        format!("dedoduro: {PLANS}a.md: the diary's copy is frozen; this change was not saved")
    );
    assert_eq!(second.stdout, "");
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

    assert_eq!(unmarked.stdout, "");
    assert_eq!(
        told(&marked),
        not_synced(&sandbox.cwd, "no project for cwd ~/work")
    );
    assert!(pending(&sandbox).is_empty());
    assert_eq!(command.code, 1);
    assert!(command.stderr.contains("no project"), "{}", command.stderr);
}

#[test]
fn folder_of_several_projects_is_dropped_from_pending_with_the_server_message() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    project(&server, "twin", REMOTE);
    let file = plan(&sandbox.cwd, "a.md", "# A");
    edited(&sandbox, &file);

    let outcome = stop(&sandbox, &sandbox.cwd);

    assert_eq!(
        told(&outcome),
        not_synced(&sandbox.cwd, "ambiguous project, 2 candidates")
    );
    assert!(pending(&sandbox).is_empty());
}

#[test]
fn unlisted_repository_beside_a_synced_one_is_refused_and_changes_nothing_of_it() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.post(
        "/api/v1/add",
        json!({"kind": "project", "title": "app", "refs": [
            {"kind": "path", "value": "~/work"},
            {"kind": "git", "value": REMOTE}
        ]}),
    );
    let (api, web) = (sandbox.cwd.join("api"), sandbox.cwd.join("web"));
    repository(&api, REMOTE);
    repository(&web, "git@example.test:org/web.git");
    plan(&api, "roadmap.md", "# api");
    stop(&sandbox, &api);
    let record = document(&server, "roadmap.md")["record"].clone();
    let file = plan(&web, "roadmap.md", "# web");
    plan(&web, "other.md", "# web only");
    edited(&sandbox, &file);

    let told = told(&stop(&sandbox, &web));
    let commands = ["sync", "pull"].map(|name| sandbox.run(&[name, web.to_str().unwrap()], ""));
    fs::remove_file(&file).unwrap();
    let after_delete = sandbox.run(&["sync", web.to_str().unwrap()], "");

    let refusal = "add this repository's `git` ref to the project app; without it the diary cannot tell this repository's documents from another's";
    assert_eq!(told, not_synced(&web, refusal));
    assert!(pending(&sandbox).is_empty());
    for outcome in commands.iter().chain([&after_delete]) {
        assert_eq!(outcome.code, 1);
        assert_eq!(outcome.stdout, "");
        assert_eq!(outcome.stderr, format!("dedo: {refusal}\n"));
    }
    assert_eq!(names(&server), ["roadmap.md"]);
    assert_eq!(document(&server, "roadmap.md")["body"], "# api");
    assert_eq!(status(&server, &record), "current");
    let pull = sandbox.run(&["pull", api.to_str().unwrap()], "");
    assert_eq!(pull.stdout, pulled(0, 1, 0), "{}", pull.stderr);
    assert_eq!(read(&api, "roadmap.md"), "# api");
    assert!(!api.join(format!("{PLANS}other.md")).exists());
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

    let message = told(&outcome);
    assert!(
        message.contains(&format!("{PLANS}.hidden.md: ")),
        "{message}"
    );
    assert!(!message.contains("secret words"));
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

fn refusing_deletions(body: &Value) -> Answer {
    let deleting = body["changes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|change| change["change"] == "deleted");
    if deleting {
        return refusing(body);
    }
    accepted(body)
}

#[test]
fn synced_file_deleted_after_a_refused_edit_marks_its_document_obsolete() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let file = plan(&sandbox.cwd, "a.md", "# A");
    sync(&sandbox);
    let record = document(&server, "a.md")["record"].clone();
    fs::write(&file, "# A\0").unwrap();
    stop(&sandbox, &sandbox.cwd);
    fs::remove_file(file).unwrap();

    stop(&sandbox, &sandbox.cwd);

    assert_eq!(status(&server, &record), "obsolete");
}

#[test]
fn refused_deletion_is_sent_again() {
    let fake = fake(|_, body| refusing_deletions(body));
    let sandbox = fake.sandbox();
    let file = plan(&sandbox.cwd, "a.md", "# A");
    stop(&sandbox, &sandbox.cwd);
    fs::remove_file(file).unwrap();
    stop(&sandbox, &sandbox.cwd);

    let output = sync(&sandbox);

    assert!(output.contains("a.md: not wanted"), "{output}");
    let deletions = fake
        .batches()
        .iter()
        .flatten()
        .filter(|change| change["change"] == "deleted")
        .count();
    assert_eq!(deletions, 2);
}

#[test]
fn held_file_survives_an_incomplete_scan() {
    let Some((_server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# newer");
    stop(&sandbox, &sandbox.cwd);
    let clone = clone_of(&sandbox, "clone");
    let file = plan(&clone, "a.md", "# older");
    let spec = write(&clone, "docs/superpowers/specs/b.md", "# B");
    stop(&sandbox, &clone);
    fs::remove_file(file).unwrap();
    let specs = spec.parent().unwrap();
    fs::set_permissions(specs, fs::Permissions::from_mode(0o000)).unwrap();

    stop(&sandbox, &clone);

    fs::set_permissions(specs, fs::Permissions::from_mode(0o755)).unwrap();
    let held = manifest_of(&sandbox, &clone)["held"].clone();
    assert!(held.get(format!("{PLANS}a.md")).is_some(), "{held}");
}

#[test]
fn file_moved_in_a_linked_worktree_becomes_a_new_document() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let tree = linked_worktree(&sandbox, "tree", "worktrees/tree");
    let file = plan(&tree, "a.md", "# A");
    stop(&sandbox, &tree);
    fs::rename(&file, file.with_file_name("b.md")).unwrap();

    stop(&sandbox, &tree);

    assert_eq!(names(&server), ["a.md", "b.md"]);
    assert_ne!(
        document(&server, "a.md")["record"],
        document(&server, "b.md")["record"]
    );
}

fn pull(sandbox: &Sandbox, arguments: &[&str]) -> String {
    let arguments: Vec<&str> = ["pull"].iter().chain(arguments).copied().collect();
    let outcome = sandbox.run(&arguments, "");
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    outcome.stdout
}

fn pulled(written: u32, already_there: u32, kept: u32) -> String {
    format!("{written} written, {already_there} already there, {kept} kept\n")
}

fn other_machine(server: &Server) -> Sandbox {
    let sandbox = server.sandbox();
    repository(&sandbox.cwd, REMOTE);
    sandbox
}

fn read(root: &Path, name: &str) -> String {
    fs::read_to_string(root.join(format!("{PLANS}{name}"))).unwrap()
}

fn differs(file: &str) -> String {
    format!(
        "{PLANS}{file} differs from the diary; dedo sync sends this version, dedo pull --force takes the diary's\n"
    )
}

fn unsent(file: &str) -> String {
    format!("{PLANS}{file} has changes that were not sent yet; the next sync sends them\n")
}

fn held_back(file: &str) -> String {
    format!("{PLANS}{file} has changes that were not sent; dedo sync sends them\n")
}

fn may_hold_a_secret(file: &str) -> String {
    format!(
        "{PLANS}{file} differs from the diary and may hold a secret the diary does not have; dedo sync sends this version, dedo pull --force takes the diary's and loses the secret\n"
    )
}

fn holds_secrets(file: &str) -> String {
    format!("{PLANS}{file} holds redacted secrets ([REDACTED:...]); put them back by hand\n")
}

fn keeps_secrets(file: &str) -> String {
    format!(
        "{PLANS}{file} is kept, because the diary's copy has redacted secrets; dedo sync sends this version\n"
    )
}

fn with_secret() -> String {
    format!("token: ghp_{}\n", "aB3".repeat(12))
}

#[test]
fn pull_recreates_files_on_a_fresh_machine() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let files = [
        (format!("{PLANS}a.md"), "# A\r\nno newline at the end"),
        ("docs/superpowers/specs/deep/b.md".to_owned(), "# Ação\n"),
    ];
    for (file, body) in &files {
        write(&sandbox.cwd, file, body);
    }
    sync(&sandbox);
    let other = other_machine(&server);

    assert_eq!(pull(&other, &[]), pulled(2, 0, 0));
    for (file, body) in &files {
        assert_eq!(fs::read(other.cwd.join(file)).unwrap(), body.as_bytes());
    }
    assert_eq!(pull(&other, &[]), pulled(0, 2, 0));
}

#[test]
fn pull_keeps_local_changes_without_force() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# diary");
    sync(&sandbox);
    let other = other_machine(&server);
    plan(&other.cwd, "a.md", "# local");

    let output = pull(&other, &[]);

    assert_eq!(output, format!("{}{}", differs("a.md"), pulled(0, 0, 1)));
    assert_eq!(read(&other.cwd, "a.md"), "# local");
}

#[test]
fn pull_force_overwrites() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# diary");
    sync(&sandbox);
    let other = other_machine(&server);
    write(&other.cwd, &format!("{PLANS}a.md"), [0xff]);

    assert_eq!(pull(&other, &["--force"]), pulled(1, 0, 0));
    assert_eq!(read(&other.cwd, "a.md"), "# diary");
}

#[test]
fn pull_updates_files_unchanged_since_the_last_sync() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# first");
    sync(&sandbox);
    let other = other_machine(&server);
    pull(&other, &[]);
    server.advance(60);
    plan(&sandbox.cwd, "a.md", "# second");
    sync(&sandbox);

    assert_eq!(pull(&other, &[]), pulled(1, 0, 0));
    assert_eq!(read(&other.cwd, "a.md"), "# second");
}

#[test]
fn pull_keeps_an_edit_the_frozen_document_refused() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# A");
    sync(&sandbox);
    let record = document(&server, "a.md")["record"].clone();
    server.post("/api/v1/set", json!({"id": record, "frozen": true}));
    server.advance(60);
    plan(&sandbox.cwd, "a.md", "# A, edited");
    stop(&sandbox, &sandbox.cwd);

    let output = pull(&sandbox, &[]);

    assert_eq!(output, format!("{}{}", held_back("a.md"), pulled(0, 0, 1)));
    assert_eq!(read(&sandbox.cwd, "a.md"), "# A, edited");
}

#[test]
fn pull_warns_about_redacted_files() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", &with_secret());
    sync(&sandbox);
    let other = other_machine(&server);

    let first = pull(&other, &[]);
    let second = pull(&other, &[]);

    assert_eq!(
        first,
        format!("{}{}", holds_secrets("a.md"), pulled(1, 0, 0))
    );
    assert_eq!(
        second,
        format!("{}{}", holds_secrets("a.md"), pulled(0, 1, 0))
    );
    assert!(read(&other.cwd, "a.md").contains("[REDACTED:github-pat]"));
}

#[test]
fn pull_never_replaces_a_file_with_a_redacted_copy() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", &with_secret());
    sync(&sandbox);
    let other = other_machine(&server);
    plan(&other.cwd, "a.md", "# local");
    let expected = format!("{}{}", keeps_secrets("a.md"), pulled(0, 0, 1));

    for (machine, body) in [(&sandbox, with_secret()), (&other, "# local".to_owned())] {
        for arguments in [&[][..], &["--force"]] {
            assert_eq!(pull(machine, arguments), expected);
            assert_eq!(read(&machine.cwd, "a.md"), body);
        }
    }
}

fn listing(documents: Vec<(String, String)>) -> Fake {
    fake(move |_, _| {
        let documents: Vec<Value> = documents
            .iter()
            .map(|(path, name)| {
                json!({"path": path, "name": name, "record": null, "body": "# diary", "redacted": false, "obsolete": false})
            })
            .collect();
        Answer::Reply(
            StatusCode::OK,
            json!({"project": null, "documents": documents, "obsolete": 0}),
        )
    })
}

fn listed(path: &str, name: &str) -> (String, String) {
    (path.to_owned(), name.to_owned())
}

#[test]
fn pull_writes_nothing_outside_the_folder() {
    let elsewhere = tempfile::TempDir::new().unwrap();
    let outside = elsewhere.path();
    let absolute = format!("{}/", outside.display());
    let fake = listing(vec![
        listed("docs/superpowers/../../", "parent.md"),
        listed(&absolute, "absolute.md"),
        listed(PLANS, "../../../../name.md"),
        listed(PLANS, &format!("{absolute}name.md")),
        listed("docs/superpowers-old/", "sibling.md"),
        listed(PLANS, "script.sh"),
        listed("docs/superpowers/linked/", "behind.md"),
        listed(PLANS, "link.md"),
        listed(PLANS, "colour\u{1b}[31m\nforged.sh"),
    ]);
    let sandbox = fake.sandbox();
    let victim = write(outside, "victim.md", "# untouched");
    fs::create_dir_all(sandbox.cwd.join(PLANS)).unwrap();
    symlink(outside, sandbox.cwd.join("docs/superpowers/linked")).unwrap();
    symlink(&victim, sandbox.cwd.join(format!("{PLANS}link.md"))).unwrap();

    let output = pull(&sandbox, &["--force"]);

    assert_eq!(
        output.matches(" is skipped, because ").count(),
        9,
        "{output}"
    );
    assert_eq!(output.lines().count(), 10, "{output}");
    assert!(!output.contains('\u{1b}'), "{output:?}");
    assert!(output.ends_with(&pulled(0, 0, 0)), "{output}");
    assert_eq!(fs::read_to_string(victim).unwrap(), "# untouched");
    assert_eq!(fs::read_dir(outside).unwrap().count(), 1);
    assert!(!sandbox.cwd.join("parent.md").exists());
    assert!(!sandbox.cwd.join("name.md").exists());
    assert!(!sandbox.cwd.join("docs/superpowers-old").exists());
    assert!(!sandbox.cwd.join(format!("{PLANS}script.sh")).exists());
}

#[test]
fn pull_names_a_file_it_cannot_write_and_goes_on() {
    let fake = listing(vec![listed(PLANS, "folder.md"), listed(PLANS, "b.md")]);
    let sandbox = fake.sandbox();
    fs::create_dir_all(sandbox.cwd.join(format!("{PLANS}folder.md"))).unwrap();

    let outcome = sandbox.run(&["pull"], "");

    assert_eq!(outcome.code, 1);
    assert_eq!(
        outcome.stdout,
        format!(
            "{PLANS}folder.md: cannot be written: it is not a regular file\n{}",
            pulled(1, 0, 0)
        )
    );
    assert_eq!(read(&sandbox.cwd, "b.md"), "# diary");
    assert_eq!(manifest_files(&sandbox), [format!("{PLANS}b.md")]);
}

#[test]
fn pull_refuses_a_linked_docs_folder() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");
    repository(&sandbox.cwd, REMOTE);
    symlink(&sandbox.dirs.home, sandbox.cwd.join("docs")).unwrap();

    let outcome = sandbox.run(&["pull"], "");

    assert_eq!(outcome.code, 1);
    assert!(
        outcome.stderr.contains("docs is a symbolic link"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn pull_of_nothing_creates_no_folder_and_needs_a_project() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let unknown = server.sandbox();
    repository(&unknown.cwd, "git@example.test:org/unknown.git");

    let empty = pull(&sandbox, &[]);
    let refused = unknown.run(&["pull"], "");

    assert_eq!(empty, pulled(0, 0, 0));
    assert!(!sandbox.cwd.join("docs").exists());
    assert_eq!(refused.code, 1);
    assert!(refused.stderr.contains("no project"), "{}", refused.stderr);
}

#[test]
fn pulled_files_are_not_sent_back() {
    let fake = listing(vec![listed(PLANS, "a.md"), listed(PLANS, "b.md")]);
    let sandbox = fake.sandbox();
    plan(&sandbox.cwd, "a.md", "# local");
    pull(&sandbox, &[]);

    let outcome = stop(&sandbox, &sandbox.cwd);

    assert_eq!(told(&outcome), "");
    assert_eq!(fake.requests.lock().unwrap().len(), 1);
    assert!(pending(&sandbox).is_empty());
}

fn second_server(sandbox: &Sandbox) -> Option<Server> {
    let server = server()?;
    project(&server, "app", REMOTE);
    sandbox.configure(&server.url, &server.token, "");
    Some(server)
}

#[test]
fn a_new_server_receives_every_file() {
    let Some((_first, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# A");
    plan(&sandbox.cwd, "b.md", "# B");
    sync(&sandbox);
    let Some(second) = second_server(&sandbox) else {
        return;
    };

    assert_eq!(sync(&sandbox), counts(2, 0, 0, 0, 0));
    assert_eq!(names(&second), ["a.md", "b.md"]);
}

#[test]
fn pull_after_a_server_change_overwrites_nothing() {
    let Some((_first, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# only on the first server");
    sync(&sandbox);
    let Some(second) = second_server(&sandbox) else {
        return;
    };
    let other = other_machine(&second);
    plan(&other.cwd, "a.md", "# from the second server");
    sync(&other);

    let output = pull(&sandbox, &[]);

    assert_eq!(output, format!("{}{}", differs("a.md"), pulled(0, 0, 1)));
    assert_eq!(read(&sandbox.cwd, "a.md"), "# only on the first server");
}

#[test]
fn pull_leaves_an_unsent_edit_to_the_next_stop() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", "# A");
    sync(&sandbox);
    server.advance(60);
    plan(&sandbox.cwd, "a.md", "# A, edited");

    let output = pull(&sandbox, &[]);
    stop(&sandbox, &sandbox.cwd);

    assert_eq!(output, format!("{}{}", unsent("a.md"), pulled(0, 0, 1)));
    assert_eq!(document(&server, "a.md")["body"], "# A, edited");
}

#[test]
fn pull_keeps_a_file_whose_secret_only_exists_here() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let secret = format!("# plan\n{}", with_secret());
    plan(&sandbox.cwd, "a.md", &secret);
    sync(&sandbox);
    let other = other_machine(&server);
    pull(&other, &[]);
    server.advance(60);
    plan(&other.cwd, "a.md", "# plan\n");
    stop(&other, &other.cwd);

    let output = pull(&sandbox, &[]);
    let automatic = stop(&sandbox, &sandbox.cwd);

    assert_eq!(
        output,
        format!("{}{}", may_hold_a_secret("a.md"), pulled(0, 0, 1))
    );
    assert_eq!(read(&sandbox.cwd, "a.md"), secret);
    assert_eq!(told(&automatic), "");
    assert_eq!(document(&server, "a.md")["body"], "# plan\n");
    assert_eq!(sync(&sandbox), counts(0, 1, 0, 0, 0));
}

#[test]
fn pull_keeps_a_secret_put_back_by_hand() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", &with_secret());
    sync(&sandbox);
    let other = other_machine(&server);
    pull(&other, &[]);
    plan(&other.cwd, "a.md", &with_secret());
    assert_eq!(sync(&other), counts(0, 0, 1, 0, 0));
    server.advance(60);
    plan(&sandbox.cwd, "a.md", "no token any more\n");
    sync(&sandbox);

    let output = pull(&other, &[]);

    assert_eq!(
        output,
        format!("{}{}", may_hold_a_secret("a.md"), pulled(0, 0, 1))
    );
    assert_eq!(read(&other.cwd, "a.md"), with_secret());
}

fn marked_obsolete(files: &str) -> String {
    format!(
        "dedoduro: marked obsolete, because the files are gone: {files}. dedo pull --obsolete writes them back"
    )
}

#[test]
fn stop_names_up_to_five_documents_it_marks_obsolete() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let files: Vec<PathBuf> = (1..=8)
        .map(|number| {
            plan(
                &sandbox.cwd,
                &format!("{number}.md"),
                &format!("# {number}"),
            )
        })
        .collect();
    plan(&sandbox.cwd, "stays.md", "# stays");
    stop(&sandbox, &sandbox.cwd);

    fs::remove_file(&files[7]).unwrap();
    let one = stop(&sandbox, &sandbox.cwd);
    for file in &files[..7] {
        fs::remove_file(file).unwrap();
    }
    let seven = stop(&sandbox, &sandbox.cwd);

    assert_eq!(told(&one), marked_obsolete(&format!("{PLANS}8.md")));
    let named = ["1", "2", "3", "4", "5"].map(|number| format!("{PLANS}{number}.md"));
    assert_eq!(
        told(&seven),
        marked_obsolete(&format!("{} and 2 more", named.join(", ")))
    );
    assert_eq!(names(&server), ["stays.md"]);
}

fn left_obsolete(sandbox: &Sandbox) {
    let files = ["a.md", "b.md"].map(|name| plan(&sandbox.cwd, name, &format!("# {name}")));
    plan(&sandbox.cwd, "c.md", "# C");
    sync(sandbox);
    for file in files {
        fs::remove_file(file).unwrap();
    }
    stop(sandbox, &sandbox.cwd);
}

#[test]
fn pull_counts_obsolete_documents_and_writes_them_when_asked() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    left_obsolete(&sandbox);
    let other = other_machine(&server);
    let hint =
        "2 obsolete documents were not written; dedo pull --obsolete writes them\n".to_owned();

    assert_eq!(pull(&other, &[]), pulled(1, 0, 0) + &hint);
    for machine in [&sandbox, &other] {
        assert_eq!(pull(machine, &["--obsolete"]), pulled(2, 1, 0));
        assert_eq!(read(&machine.cwd, "a.md"), "# a.md");
    }
}

#[test]
fn file_pulled_from_an_obsolete_document_makes_it_current_at_the_next_stop() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    let other = other_machine(&server);
    for machine in [&sandbox, &other] {
        left_obsolete(&sandbox);
        assert_eq!(names(&server), ["c.md"]);
        pull(machine, &["--obsolete"]);

        let outcome = stop(machine, &machine.cwd);

        assert_eq!(outcome.stdout, "");
        assert_eq!(names(&server), ["a.md", "b.md", "c.md"]);
    }
}

#[test]
fn pull_never_replaces_a_file_with_an_obsolete_document() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    left_obsolete(&sandbox);
    let other = other_machine(&server);
    plan(&other.cwd, "a.md", "# local");

    for arguments in [&["--obsolete"][..], &["--obsolete", "--force"]] {
        let output = pull(&other, arguments);

        assert!(
            output.starts_with(&format!(
                "{PLANS}a.md is kept, because the diary's copy is obsolete\n"
            )),
            "{output}"
        );
        assert!(output.ends_with(" 1 kept\n"), "{output}");
        assert_eq!(read(&other.cwd, "a.md"), "# local");
    }
}

#[test]
fn pull_warns_about_secrets_in_an_obsolete_document() {
    let Some((_server, sandbox)) = diary() else {
        return;
    };
    let file = plan(&sandbox.cwd, "a.md", &with_secret());
    plan(&sandbox.cwd, "b.md", "# B");
    sync(&sandbox);
    fs::remove_file(file).unwrap();
    sync(&sandbox);

    let output = pull(&sandbox, &["--obsolete"]);

    assert_eq!(
        output,
        format!("{}{}", holds_secrets("a.md"), pulled(1, 1, 0))
    );
}

#[test]
fn sync_command_sends_the_real_text_once_its_secret_is_allowed() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", &with_secret());
    stop(&sandbox, &sandbox.cwd);
    server.post(
        "/api/v1/define",
        json!({"what": "secret_exception", "rule": "github-pat", "value": format!("ghp_{}", "aB3".repeat(12))}),
    );
    server.advance(60);

    let automatic = stop(&sandbox, &sandbox.cwd);

    assert_eq!(automatic.stdout, "");
    assert!(
        document(&server, "a.md")["body"]
            .as_str()
            .unwrap()
            .contains("[REDACTED:")
    );
    assert_eq!(sync(&sandbox), counts(0, 1, 0, 0, 0));
    assert_eq!(document(&server, "a.md")["body"], with_secret());
    assert_eq!(sync(&sandbox), "nothing to send\n");
}

#[test]
fn sync_command_sends_a_file_that_pull_kept_from_a_redacted_copy() {
    let Some((server, sandbox)) = diary() else {
        return;
    };
    plan(&sandbox.cwd, "a.md", &with_secret());
    sync(&sandbox);
    let other = other_machine(&server);
    pull(&other, &[]);
    server.advance(60);
    plan(&sandbox.cwd, "a.md", &format!("# again\n{}", with_secret()));
    sync(&sandbox);

    let output = pull(&other, &[]);
    let automatic = stop(&other, &other.cwd);

    assert_eq!(
        output,
        format!("{}{}", keeps_secrets("a.md"), pulled(0, 0, 1))
    );
    assert_eq!(automatic.stdout, "");
    server.advance(60);
    assert_eq!(sync(&other), counts(0, 1, 0, 0, 0));
    assert_eq!(document(&server, "a.md")["body"], read(&other.cwd, "a.md"));
}
