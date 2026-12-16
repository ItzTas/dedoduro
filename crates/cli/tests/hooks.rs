mod support;

use serde_json::{Value, json};
use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};
use support::{Sandbox, Server, server};

const HANDOFF_REASON: &str = "Write the dedoduro handoff: edit(id: \"current\") with what was done, where you stopped and the next step.";

fn fixture(name: &str, stop_hook_active: Option<bool>) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(format!("{name}-input.jsonl"));
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|input| {
            stop_hook_active.is_none_or(|wanted| input["stop_hook_active"] == json!(wanted))
        })
        .unwrap()
}

fn hook(sandbox: &Sandbox, event: &str, input: &Value) -> support::Outcome {
    sandbox.run(&["hook", "claude-code", event], &input.to_string())
}

fn answer(outcome: &support::Outcome) -> Value {
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    serde_json::from_str(&outcome.stdout).unwrap_or_else(|_| panic!("not JSON: {}", outcome.stdout))
}

fn context_of(outcome: &support::Outcome) -> String {
    let value = answer(outcome);
    assert_eq!(value["hookSpecificOutput"]["hookEventName"], "SessionStart");
    value["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn repository(root: &Path, remote: &str) {
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(
        root.join(".git/config"),
        format!(
            "[core]\n\tbare = false\n[remote \"upstream\"]\n\turl = git@example.test:other/app.git\n[remote \"origin\"]\n\turl = {remote}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        ),
    )
    .unwrap();
}

fn silent_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        let _held: Vec<_> = listener.incoming().flatten().collect();
    });
    url
}

fn panel_cache(sandbox: &Sandbox) -> PathBuf {
    sandbox.dirs.cache.join("panel")
}

fn refused_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

fn session_start_input(sandbox: &Sandbox, session: &str) -> Value {
    let mut input = fixture("session-start", None);
    input["session_id"] = json!(session);
    input["cwd"] = json!(sandbox.cwd.to_str().unwrap());
    input
}

#[test]
fn pre_tool_use_adds_session_cwd_and_remote() {
    let sandbox = Sandbox::new();
    let project = sandbox.dirs.home.join("work/app");
    repository(&project, "git@example.test:org/app.git");
    let source = project.join("src");
    fs::create_dir_all(&source).unwrap();
    let mut input = fixture("pre-tool-use", None);
    input["cwd"] = json!(source.to_str().unwrap());

    let outcome = hook(&sandbox, "pre-tool-use", &input);

    let output = &answer(&outcome)["hookSpecificOutput"];
    assert_eq!(output["hookEventName"], "PreToolUse");
    assert_eq!(output["permissionDecision"], "allow");
    assert_eq!(
        output["updatedInput"],
        json!({
            "text": "hi",
            "session": input["session_id"],
            "cwd": "~/work/app/src",
            "git_remote": "git@example.test:org/app.git"
        })
    );
}

#[test]
fn pre_tool_use_needs_no_server() {
    let sandbox = Sandbox::new();
    let input = fixture("pre-tool-use", None);

    let outcome = hook(&sandbox, "pre-tool-use", &input);

    let output = &answer(&outcome)["hookSpecificOutput"];
    assert_eq!(
        output["updatedInput"],
        json!({
            "text": "hi",
            "session": input["session_id"],
            "cwd": "/tmp/claude-1000/probe-cwd"
        })
    );
}

#[test]
fn pre_tool_use_passes_the_subagent_id() {
    let sandbox = Sandbox::new();
    let mut input = fixture("pre-tool-use", None);
    input["agent_id"] = json!("agent-7");

    let outcome = hook(&sandbox, "pre-tool-use", &input);

    assert_eq!(
        answer(&outcome)["hookSpecificOutput"]["updatedInput"]["agent"],
        "agent-7"
    );
}

#[test]
fn pre_tool_use_replaces_home_only_as_a_whole_component() {
    let sandbox = Sandbox::new();
    let home = sandbox.dirs.home.to_str().unwrap().to_owned();
    let mut input = fixture("pre-tool-use", None);

    input["cwd"] = json!(home);
    let at_home = hook(&sandbox, "pre-tool-use", &input);
    input["cwd"] = json!(format!("{home}2/project"));
    let lookalike = hook(&sandbox, "pre-tool-use", &input);

    assert_eq!(
        answer(&at_home)["hookSpecificOutput"]["updatedInput"]["cwd"],
        "~"
    );
    assert_eq!(
        answer(&lookalike)["hookSpecificOutput"]["updatedInput"]["cwd"],
        format!("{home}2/project")
    );
}

#[test]
fn pre_tool_use_follows_a_worktree_to_the_shared_config() {
    let sandbox = Sandbox::new();
    let main = sandbox.dirs.home.join("main");
    repository(&main, "git@example.test:org/app.git");
    let admin = main.join(".git/worktrees/feature");
    fs::create_dir_all(&admin).unwrap();
    fs::write(admin.join("commondir"), "../..\n").unwrap();
    let worktree = sandbox.dirs.home.join("feature");
    fs::create_dir_all(worktree.join("src")).unwrap();
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", admin.display()),
    )
    .unwrap();
    let mut input = fixture("pre-tool-use", None);
    input["cwd"] = json!(worktree.join("src").to_str().unwrap());

    let outcome = hook(&sandbox, "pre-tool-use", &input);

    assert_eq!(
        answer(&outcome)["hookSpecificOutput"]["updatedInput"]["git_remote"],
        "git@example.test:org/app.git"
    );
}

#[test]
fn pre_tool_use_does_not_send_credentials_in_the_remote() {
    let sandbox = Sandbox::new();
    repository(&sandbox.cwd, "https://user:secret@example.test/org/app.git");
    let mut input = fixture("pre-tool-use", None);
    input["cwd"] = json!(sandbox.cwd.to_str().unwrap());

    let outcome = hook(&sandbox, "pre-tool-use", &input);

    assert_eq!(
        answer(&outcome)["hookSpecificOutput"]["updatedInput"]["git_remote"],
        "https://example.test/org/app.git"
    );
}

#[test]
fn pre_tool_use_prints_nothing_for_input_it_cannot_read() {
    let sandbox = Sandbox::new();

    let outcome = sandbox.run(&["hook", "claude-code", "pre-tool-use"], "not json");

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn session_start_prints_panel() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let project = server.project("alpha", "~/work");

    let outcome = hook(
        &sandbox,
        "session-start",
        &session_start_input(&sandbox, "s-1"),
    );

    let panel = context_of(&outcome);
    assert!(panel.starts_with("alpha: no handoff | "), "{panel}");
    let cached = fs::read_to_string(panel_cache(&sandbox).join(format!("{project}.txt"))).unwrap();
    assert_eq!(cached, panel);
}

#[test]
fn session_start_prints_nothing_outside_projects() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/elsewhere");

    let outcome = hook(
        &sandbox,
        "session-start",
        &session_start_input(&sandbox, "s-1"),
    );

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn session_start_prints_the_reason_for_an_ambiguous_folder() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    server.project("beta", "~/work");

    let outcome = hook(
        &sandbox,
        "session-start",
        &session_start_input(&sandbox, "s-1"),
    );

    let reason = context_of(&outcome);
    assert!(
        reason.contains("alpha") && reason.contains("beta"),
        "{reason}"
    );
    assert_eq!(reason.lines().count(), 1);
}

#[test]
fn session_start_falls_back_to_cache_within_timeout() {
    let sandbox = Sandbox::logged_in(&silent_server(), "ddr_token");
    fs::create_dir_all(panel_cache(&sandbox)).unwrap();
    fs::write(
        panel_cache(&sandbox).join("folders.json"),
        r#"{"~/work":"project-1"}"#,
    )
    .unwrap();
    fs::write(
        panel_cache(&sandbox).join("project-1.txt"),
        "alpha: no handoff",
    )
    .unwrap();

    let started = Instant::now();
    let outcome = hook(
        &sandbox,
        "session-start",
        &session_start_input(&sandbox, "s-1"),
    );

    assert!(started.elapsed() < Duration::from_millis(2500));
    assert_eq!(context_of(&outcome), "(stale) alpha: no handoff");
}

#[test]
fn session_start_says_the_server_is_unreachable_without_a_cache() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");

    let outcome = hook(
        &sandbox,
        "session-start",
        &session_start_input(&sandbox, "s-1"),
    );

    assert_eq!(context_of(&outcome), "dedoduro: server unreachable");
}

#[test]
fn session_start_prints_nothing_when_the_level_is_off() {
    let sandbox = Sandbox::new();
    sandbox.configure(&refused_server(), "ddr_token", "[panel]\nlevel = \"off\"\n");

    let outcome = hook(
        &sandbox,
        "session-start",
        &session_start_input(&sandbox, "s-1"),
    );

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn session_start_without_a_login_says_so() {
    let sandbox = Sandbox::new();

    let outcome = hook(
        &sandbox,
        "session-start",
        &session_start_input(&sandbox, "s-1"),
    );

    assert_eq!(
        outcome.stdout,
        "{\"hookSpecificOutput\":{\"hookEventName\":\"SessionStart\",\"additionalContext\":\"dedoduro: not logged in (run dedo login)\"}}\n"
    );
}

fn needing_handoff(server: &Server, session: &str) {
    server.post(
        "/api/v1/session/start",
        json!({"session": session, "cwd": "~/elsewhere", "level": "off"}),
    );
    server.advance(10);
    server.post(
        "/api/v1/add",
        json!({"kind": "note", "project": "none", "body": "made", "session": session}),
    );
}

fn stop_input(session: &str, active: bool) -> Value {
    let mut input = fixture("stop", Some(active));
    input["session_id"] = json!(session);
    input
}

#[test]
fn stop_blocks_once_when_handoff_needed() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    needing_handoff(&server, "s-1");

    let outcome = hook(&sandbox, "stop", &stop_input("s-1", false));

    assert_eq!(
        answer(&outcome),
        json!({"decision": "block", "reason": HANDOFF_REASON})
    );
}

#[test]
fn stop_is_silent_when_stop_hook_active() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    needing_handoff(&server, "s-1");

    let outcome = hook(&sandbox, "stop", &stop_input("s-1", true));

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn stop_is_silent_when_no_handoff_is_needed() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.post(
        "/api/v1/session/start",
        json!({"session": "s-1", "cwd": "~/elsewhere", "level": "off"}),
    );

    let outcome = hook(&sandbox, "stop", &stop_input("s-1", false));

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn stop_is_silent_when_the_server_is_unreachable() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");

    let outcome = hook(&sandbox, "stop", &stop_input("s-1", false));

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}
