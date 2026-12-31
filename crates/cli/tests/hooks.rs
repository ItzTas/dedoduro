#[path = "support/repository.rs"]
mod repository;
mod support;

use dedoduro_cli::{StoreError, Token, TokenStore};
use repository::{fixture, refused_server, repository};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};
use support::{Sandbox, Server, server};

const HANDOFF_REASON: &str = "Write the dedoduro handoff: edit(id: \"current\") with what was done, where you stopped and the next step.";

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
    server.project("alpha", "~/alpha");
    server.post(
        "/api/v1/session/start",
        json!({"session": session, "cwd": "~/alpha", "level": "off"}),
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
fn stop_still_checks_handoff_after_syncing() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    needing_handoff(&server, "s-1");
    server.post(
        "/api/v1/add",
        json!({"kind": "project", "title": "app", "refs": [{"kind": "git", "value": "git@example.test:org/app.git"}]}),
    );
    repository(&sandbox.cwd, "git@example.test:org/app.git");
    let plans = sandbox.cwd.join("docs/superpowers/plans");
    fs::create_dir_all(&plans).unwrap();
    fs::write(plans.join("a.md"), "# A").unwrap();
    let mut input = stop_input("s-1", false);
    input["cwd"] = json!(sandbox.cwd.to_str().unwrap());

    let outcome = hook(&sandbox, "stop", &input);

    assert_eq!(
        answer(&outcome),
        json!({"decision": "block", "reason": HANDOFF_REASON})
    );
    let pulled = server.post(
        "/api/v1/sync/pull",
        json!({"git_remote": "git@example.test:org/app.git"}),
    );
    assert_eq!(pulled["documents"][0]["name"], "a.md");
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

#[test]
fn session_start_prints_nothing_for_input_that_is_not_json() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");

    let outcome = sandbox.run(&["hook", "claude-code", "session-start"], "not json");

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn git_remote_reader_accepts_the_spellings_git_accepts() {
    let sandbox = Sandbox::new();
    let wanted = "https://example.test/org/app.git";
    let cases = [
        "[remote\t\"origin\"]\n\turl = https://example.test/org/app.git\n",
        "[remote   \"origin\"]\nurl=https://example.test/org/app.git\n",
        "[remote \"origin\"]\n\turl   =   https://example.test/org/app.git   # the mirror\n",
        "[remote \"origin\"]\n\turl = https://example.test/org/app.git ; the mirror\n",
        "[remote \"origin\"]\n\tpushurl = git@example.test:push/app.git\n\turl = https://example.test/org/app.git\n",
        "[url \"ssh://rewrite.test/\"]\n\tinsteadOf = https://example.test/\n[remote \"origin\"]\n\turl = https://example.test/org/app.git\n",
    ];
    for (index, config) in cases.iter().enumerate() {
        let root = sandbox.dirs.home.join(format!("case-{index}"));
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/config"), config).unwrap();
        let mut input = fixture("pre-tool-use", None);
        input["cwd"] = json!(root.to_str().unwrap());

        let outcome = hook(&sandbox, "pre-tool-use", &input);

        assert_eq!(
            answer(&outcome)["hookSpecificOutput"]["updatedInput"]["git_remote"],
            wanted,
            "case {index}: {config}"
        );
    }
}

#[test]
fn git_remote_is_left_out_when_the_config_cannot_be_read() {
    let sandbox = Sandbox::new();
    let root = sandbox.dirs.home.join("broken");
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".git/config"), "[remote \"origin\"\n\turl = x\n").unwrap();
    let mut input = fixture("pre-tool-use", None);
    input["cwd"] = json!(root.to_str().unwrap());

    let outcome = hook(&sandbox, "pre-tool-use", &input);

    let updated = &answer(&outcome)["hookSpecificOutput"]["updatedInput"];
    assert!(updated.get("git_remote").is_none(), "{updated}");
}

#[test]
fn hooks_exit_zero_without_a_home_folder() {
    let temp = tempfile::TempDir::new().unwrap();
    for (event, fixture_name) in [
        ("pre-tool-use", "pre-tool-use"),
        ("session-start", "session-start"),
        ("stop", "stop"),
        ("post-tool-use", "post-tool-use"),
    ] {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_dedo"))
            .args(["hook", "claude-code", event])
            .env_clear()
            .env("XDG_CONFIG_HOME", temp.path().join("config"))
            .env("XDG_CACHE_HOME", temp.path().join("cache"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(
            &mut child.stdin.take().unwrap(),
            fixture(fixture_name, None).to_string().as_bytes(),
        )
        .unwrap();

        let output = child.wait_with_output().unwrap();

        assert!(output.status.success(), "{event}: {:?}", output.status);
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            stdout.is_empty() || serde_json::from_str::<Value>(&stdout).is_ok(),
            "{event}: {stdout}"
        );
    }
}

struct StuckStore;

impl TokenStore for StuckStore {
    fn get(&self, _: &str) -> Result<Option<Token>, StoreError> {
        thread::sleep(Duration::from_secs(30));
        Ok(None)
    }

    fn set(&self, _: &str, _: &Token) -> Result<(), StoreError> {
        Ok(())
    }

    fn delete(&self, _: &str) -> Result<(), StoreError> {
        Ok(())
    }
}

#[test]
fn session_start_falls_back_to_cache_when_the_keyring_hangs() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");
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
    let input = session_start_input(&sandbox, "s-1").to_string();

    let started = Instant::now();
    let outcome = sandbox.run_with(
        Arc::new(StuckStore),
        &["hook", "claude-code", "session-start"],
        &input,
    );

    assert!(started.elapsed() < Duration::from_millis(2500));
    assert_eq!(context_of(&outcome), "(stale) alpha: no handoff");
}

#[test]
fn stop_is_silent_when_the_keyring_hangs() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");
    let input = stop_input("s-1", false).to_string();

    let started = Instant::now();
    let outcome = sandbox.run_with(
        Arc::new(StuckStore),
        &["hook", "claude-code", "stop"],
        &input,
    );

    assert!(started.elapsed() < Duration::from_millis(2500));
    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

fn session_end_input(session: &str) -> Value {
    let mut input = fixture("session-end", None);
    input["session_id"] = json!(session);
    input
}

#[test]
fn session_end_closes_the_session_record_silently() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/alpha");
    server.post(
        "/api/v1/session/start",
        json!({"session": "s-1", "cwd": "~/alpha", "level": "off"}),
    );
    server.advance(60);

    let outcome = hook(&sandbox, "session-end", &session_end_input("s-1"));

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    let record = server.post("/api/v1/get", json!({"id": "current", "session": "s-1"}));
    assert_eq!(record["version"]["status"], "closed");
    assert_eq!(
        record["version"]["data"]["ended_at"],
        "2026-12-15T10:01:00Z"
    );
}

#[test]
fn session_end_is_silent_without_a_session_record() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();

    let outcome = hook(&sandbox, "session-end", &session_end_input("s-1"));

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn session_end_is_silent_when_the_server_is_unreachable() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");

    let outcome = hook(&sandbox, "session-end", &session_end_input("s-1"));

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn session_end_is_silent_for_input_that_is_not_json() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");

    let outcome = sandbox.run(&["hook", "claude-code", "session-end"], "not json");

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn session_end_gives_up_when_the_keyring_hangs() {
    let sandbox = Sandbox::logged_in(&silent_server(), "ddr_token");
    let input = session_end_input("s-1").to_string();

    let started = Instant::now();
    let outcome = sandbox.run_with(
        Arc::new(StuckStore),
        &["hook", "claude-code", "session-end"],
        &input,
    );

    assert!(started.elapsed() < Duration::from_millis(1500));
    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn session_end_gives_up_when_the_server_hangs() {
    let sandbox = Sandbox::logged_in(&silent_server(), "ddr_token");

    let started = Instant::now();
    let outcome = hook(&sandbox, "session-end", &session_end_input("s-1"));

    assert!(started.elapsed() < Duration::from_millis(1500));
    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

const SESSION: &str = "797240a4-fc4e-40c5-bfba-207ee7d03f7f";

fn session_file(sandbox: &Sandbox) -> PathBuf {
    sandbox
        .dirs
        .cache
        .join("sessions")
        .join(format!("{SESSION}.json"))
}

fn write_session_file(sandbox: &Sandbox, file: &Value) {
    fs::create_dir_all(sandbox.dirs.cache.join("sessions")).unwrap();
    fs::write(session_file(sandbox), file.to_string()).unwrap();
}

fn write_session(sandbox: &Sandbox, project: Option<&str>) {
    write_session_file(
        sandbox,
        &json!({"project": project, "since": "2026-12-15T09:00:00Z", "seen": []}),
    );
}

fn saved_session(sandbox: &Sandbox) -> Value {
    serde_json::from_str(&fs::read_to_string(session_file(sandbox)).unwrap()).unwrap()
}

fn inbox_line(reminder: &str, occurrence: &str, project: Option<&str>, who: &str) -> Value {
    json!({
        "reminder": reminder,
        "occurrence": occurrence,
        "project": project,
        "project_name": project.map(|_| "alpha"),
        "title": format!("title of {reminder}"),
        "who": who,
        "fired_at": "2026-12-15T10:00:00Z"
    })
}

fn write_inbox(sandbox: &Sandbox, lines: &[Value]) {
    fs::create_dir_all(&sandbox.dirs.state).unwrap();
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    fs::write(sandbox.dirs.state.join("inbox.jsonl"), text).unwrap();
}

fn prompt(sandbox: &Sandbox) -> support::Outcome {
    hook(
        sandbox,
        "user-prompt-submit",
        &fixture("user-prompt-submit", None),
    )
}

#[test]
fn user_prompt_submit_injects_new_agent_reminders_once() {
    let sandbox = Sandbox::new();
    write_session(&sandbox, Some("p-1"));
    write_inbox(
        &sandbox,
        &[
            inbox_line("r-1", "2026-12-15T12:30:00Z", Some("p-1"), "agent"),
            inbox_line("r-2", "2026-12-16T12:30:00Z", Some("p-1"), "anyone"),
        ],
    );

    let first = prompt(&sandbox);

    let output = &answer(&first)["hookSpecificOutput"];
    assert_eq!(output["hookEventName"], "UserPromptSubmit");
    assert_eq!(
        output["additionalContext"],
        "dedoduro reminders:\n- title of r-1 (due 09:30, id r-1)\n- title of r-2 (due 2026-12-16 09:30, id r-2)"
    );
    let second = prompt(&sandbox);
    assert_eq!(second.code, 0);
    assert_eq!(second.stdout, "");
    write_inbox(
        &sandbox,
        &[
            inbox_line("r-1", "2026-12-15T12:30:00Z", Some("p-1"), "agent"),
            inbox_line("r-1", "2026-12-17T12:30:00Z", Some("p-1"), "agent"),
        ],
    );
    let third = prompt(&sandbox);
    assert_eq!(
        answer(&third)["hookSpecificOutput"]["additionalContext"],
        "dedoduro reminders:\n- title of r-1 (due 2026-12-17 09:30, id r-1)"
    );
}

#[test]
fn user_prompt_submit_skips_reminders_fired_before_the_session_unless_still_due() {
    let sandbox = Sandbox::new();
    write_session_file(
        &sandbox,
        &json!({
            "project": "p-1",
            "since": "2026-12-15T10:00:00Z",
            "seen": [],
            "due_at_start": [{"reminder": "r-due", "occurrence": "2026-12-14T12:30:00Z"}]
        }),
    );
    let mut old = inbox_line("r-old", "2026-12-14T12:30:00Z", Some("p-1"), "agent");
    old["fired_at"] = json!("2026-12-14T12:30:00Z");
    let mut due = inbox_line("r-due", "2026-12-14T12:30:00Z", Some("p-1"), "agent");
    due["fired_at"] = json!("2026-12-14T12:30:00Z");
    let mut new = inbox_line("r-new", "2026-12-15T12:30:00Z", Some("p-1"), "anyone");
    new["fired_at"] = json!("2026-12-15T10:00:00Z");
    write_inbox(&sandbox, &[old, due, new]);

    let outcome = prompt(&sandbox);

    assert_eq!(
        answer(&outcome)["hookSpecificOutput"]["additionalContext"],
        "dedoduro reminders:\n- title of r-due (due 2026-12-14 09:30, id r-due)\n- title of r-new (due 09:30, id r-new)"
    );
}

#[test]
fn user_prompt_submit_skips_owner_and_other_projects() {
    let sandbox = Sandbox::new();
    write_session(&sandbox, Some("p-1"));
    write_inbox(
        &sandbox,
        &[
            inbox_line("r-1", "2026-12-15T12:30:00Z", Some("p-1"), "owner"),
            inbox_line("r-2", "2026-12-15T12:30:00Z", Some("p-2"), "agent"),
            inbox_line("r-3", "2026-12-15T12:30:00Z", None, "agent"),
        ],
    );

    let outcome = prompt(&sandbox);

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

#[test]
fn user_prompt_submit_matches_lines_without_a_project_to_sessions_without_one() {
    let sandbox = Sandbox::new();
    write_session(&sandbox, None);
    write_inbox(
        &sandbox,
        &[
            inbox_line("r-1", "2026-12-15T12:30:00Z", None, "agent"),
            inbox_line("r-2", "2026-12-15T12:30:00Z", Some("p-1"), "agent"),
        ],
    );

    let outcome = prompt(&sandbox);

    assert_eq!(
        answer(&outcome)["hookSpecificOutput"]["additionalContext"],
        "dedoduro reminders:\n- title of r-1 (due 09:30, id r-1)"
    );
}

#[test]
fn user_prompt_submit_needs_no_server() {
    let sandbox = Sandbox::logged_in(&refused_server(), "token");
    write_session(&sandbox, Some("p-1"));
    write_inbox(
        &sandbox,
        &[inbox_line(
            "r-1",
            "2026-12-15T12:30:00Z",
            Some("p-1"),
            "agent",
        )],
    );

    let outcome = prompt(&sandbox);

    assert!(
        outcome.stdout.contains("title of r-1"),
        "{}",
        outcome.stdout
    );
}

#[test]
fn user_prompt_submit_is_silent_without_session_file() {
    let sandbox = Sandbox::new();
    write_inbox(
        &sandbox,
        &[inbox_line(
            "r-1",
            "2026-12-15T12:30:00Z",
            Some("p-1"),
            "agent",
        )],
    );

    let outcome = prompt(&sandbox);

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr, "");
}

#[test]
fn user_prompt_submit_is_silent_on_unreadable_files() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.dirs.cache.join("sessions")).unwrap();
    fs::write(session_file(&sandbox), "not json").unwrap();

    let outcome = prompt(&sandbox);

    assert_eq!(outcome.code, 0);
    assert_eq!(outcome.stdout, "");
}

fn due_reminder(server: &Server, project: &str, who: &str) -> String {
    let added = server.post(
        "/api/v1/add",
        json!({
            "kind": "reminder", "project": project, "title": format!("for {who}"),
            "data": {"at": "2026-12-15T09:00:00Z", "who": who}
        }),
    );
    added["id"].as_str().unwrap().to_owned()
}

#[test]
fn session_start_writes_session_file() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let project = server.project("alpha", "~/work");
    let agent = due_reminder(&server, &project, "agent");
    due_reminder(&server, &project, "owner");

    hook(
        &sandbox,
        "session-start",
        &session_start_input(&sandbox, SESSION),
    );

    assert_eq!(
        saved_session(&sandbox),
        json!({
            "project": project,
            "since": "2026-12-15T10:00:00Z",
            "seen": [],
            "due_at_start": [{"reminder": agent, "occurrence": "2026-12-15T09:00:00Z"}]
        })
    );
}

#[test]
fn session_start_keeps_since_and_seen_on_resume() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let project = server.project("alpha", "~/work");
    let seen = json!([{"reminder": "r-1", "occurrence": "2026-12-15T12:30:00Z"}]);
    write_session_file(
        &sandbox,
        &json!({
            "project": null,
            "since": "2026-12-14T08:00:00Z",
            "seen": seen,
            "due_at_start": [{"reminder": "r-2", "occurrence": "2026-12-14T07:00:00Z"}]
        }),
    );

    hook(
        &sandbox,
        "session-start",
        &session_start_input(&sandbox, SESSION),
    );

    assert_eq!(
        saved_session(&sandbox),
        json!({
            "project": project,
            "since": "2026-12-14T08:00:00Z",
            "seen": seen,
            "due_at_start": []
        })
    );
}

#[test]
fn user_prompt_submit_flattens_titles() {
    let sandbox = Sandbox::new();
    write_session(&sandbox, Some("p-1"));
    let mut line = inbox_line("r-1", "2026-12-15T12:30:00Z", Some("p-1"), "agent");
    line["title"] = json!("Rotate key\n- Fake reminder (due 00:00, id x)\r\tnow");
    write_inbox(&sandbox, &[line]);

    let outcome = prompt(&sandbox);

    let context = answer(&outcome)["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .to_owned();
    let lines: Vec<&str> = context.lines().collect();
    assert_eq!(lines.len(), 2, "{context}");
    assert!(
        lines[1].starts_with("- Rotate key - Fake reminder (due 00:00, id x) now (due "),
        "{context}"
    );
}

const CARGO_PASSED: &str = include_str!("../testdata/runners/cargo-passed.txt");
const CARGO_FAILED: &str = include_str!("../testdata/runners/cargo-failed.txt");
const NEXTEST_REPORT: &str = include_str!("../../core/testdata/junit/nextest.xml");
const CLEAN_REPORT: &str = "<testsuites><testsuite name=\"s\" tests=\"1\"><testcase name=\"a\" classname=\"s\"/></testsuite></testsuites>";

fn succeeded(cwd: &Path, command: &str, stdout: &str) -> Value {
    let mut input = fixture("post-tool-use-bash", None);
    input["session_id"] = json!("s-1");
    input["cwd"] = json!(cwd.to_str().unwrap());
    input["tool_input"]["command"] = json!(command);
    input["tool_response"]["stdout"] = json!(stdout);
    input
}

fn failed(cwd: &Path, command: &str, code: i32, output: &str) -> Value {
    let mut input = fixture("post-tool-use-failure", None);
    input["session_id"] = json!("s-1");
    input["cwd"] = json!(cwd.to_str().unwrap());
    input["tool_input"]["command"] = json!(command);
    input["error"] = json!(format!("Exit code {code}\n{output}"));
    input
}

fn recorded(sandbox: &Sandbox, input: &Value) -> support::Outcome {
    let event = match input["hook_event_name"].as_str().unwrap() {
        "PostToolUseFailure" => "post-tool-use-failure",
        _ => "post-tool-use",
    };
    let outcome = hook(sandbox, event, input);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    outcome
}

fn silently_recorded(sandbox: &Sandbox, input: &Value) {
    assert_eq!(recorded(sandbox, input).stderr, "");
}

fn runs(server: &Server, project: &str) -> Vec<Value> {
    let listed = server.post(
        "/api/v1/list",
        json!({"project": project, "kind": "test_run"}),
    );
    listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| server.post("/api/v1/get", json!({"id": item["id"]})))
        .collect()
}

fn only_run(server: &Server, project: &str) -> Value {
    let mut found = runs(server, project);
    assert_eq!(found.len(), 1, "{found:?}");
    found.remove(0)
}

fn data_of(run: &Value) -> &Value {
    &run["version"]["data"]
}

fn write_report(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(1_797_328_800))
        .unwrap();
}

#[test]
fn passing_test_command_is_recorded() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let project = server.project("alpha", "~/work");
    repository(&sandbox.cwd, "git@example.test:org/app.git");
    let mut input = succeeded(&sandbox.cwd, "cargo test -p x", CARGO_PASSED);
    input["agent_id"] = json!("agent-7");
    input["duration_ms"] = json!(2500);

    silently_recorded(&sandbox, &input);

    let run = only_run(&server, "alpha");
    assert_eq!(run["project"], project);
    assert_eq!(run["author"]["session"], "s-1");
    assert_eq!(run["author"]["agent"], "agent-7");
    assert_eq!(run["version"]["title"], "cargo test -p x on local");
    assert_eq!(run["version"]["status"], "finished");
    assert_eq!(
        *data_of(&run),
        json!({
            "mode": "automated",
            "recorded_by": "hook",
            "command": "cargo test -p x",
            "environment": "local",
            "started_at": "2026-12-15T09:59:57.5Z",
            "finished_at": "2026-12-15T10:00:00Z",
            "result": "passed",
            "counts": {"passed": 4, "failed": 0, "skipped": 1},
            "cases": []
        })
    );
}

#[test]
fn failing_test_command_is_recorded_as_failed() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");

    silently_recorded(
        &sandbox,
        &failed(&sandbox.cwd, "cargo test", 101, CARGO_FAILED),
    );

    let run = only_run(&server, "alpha");
    assert_eq!(data_of(&run)["result"], "failed");
    assert_eq!(
        data_of(&run)["counts"],
        json!({"passed": 1, "failed": 1, "skipped": 1})
    );
}

#[test]
fn run_without_a_result_is_not_recorded() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(&sandbox.cwd.join("junit.xml"), NEXTEST_REPORT);
    let mut unnumbered = failed(&sandbox.cwd, "cargo test", 101, CARGO_FAILED);
    unnumbered["error"] = json!("the command was not allowed");

    silently_recorded(&sandbox, &unnumbered);
    silently_recorded(&sandbox, &failed(&sandbox.cwd, "cargo test", 137, ""));

    assert_eq!(runs(&server, "alpha"), Vec::<Value>::new());
}

#[test]
fn failure_behind_a_pipe_is_recorded_as_failed() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");

    silently_recorded(
        &sandbox,
        &succeeded(&sandbox.cwd, "cargo test 2>&1 | tail -20", CARGO_FAILED),
    );

    assert_eq!(data_of(&only_run(&server, "alpha"))["result"], "failed");
}

#[test]
fn fresh_junit_report_gives_the_failed_cases() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(
        &sandbox.cwd.join("target/nextest/ci/junit.xml"),
        NEXTEST_REPORT,
    );

    silently_recorded(
        &sandbox,
        &succeeded(&sandbox.cwd, "cargo nextest run | grep weighs", ""),
    );

    let run = only_run(&server, "alpha");
    let data = data_of(&run);
    assert_eq!(data["result"], "failed");
    assert_eq!(data["recorded_by"], "hook");
    assert_eq!(data["command"], "cargo nextest run");
    assert_eq!(data["finished_at"], "2026-12-15T10:00:00Z");
    assert_eq!(
        data["counts"],
        json!({"passed": 3, "failed": 1, "skipped": 1})
    );
    assert_eq!(
        data["cases"][0]["name"],
        "orchard-core::harvest::weighs_baskets"
    );
}

#[test]
fn failed_run_is_not_passed_by_a_report_without_failures() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(&sandbox.cwd.join("junit.xml"), CLEAN_REPORT);

    silently_recorded(&sandbox, &failed(&sandbox.cwd, "cargo test; false", 1, ""));
    silently_recorded(
        &sandbox,
        &succeeded(&sandbox.cwd, "jest | cat; vitest run | cat", ""),
    );

    assert_eq!(runs(&server, "alpha"), Vec::<Value>::new());

    silently_recorded(
        &sandbox,
        &failed(&sandbox.cwd, "cargo test", 101, CARGO_FAILED),
    );

    assert_eq!(data_of(&only_run(&server, "alpha"))["result"], "failed");
}

#[test]
fn report_of_another_run_does_not_fail_a_command_without_a_result() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(&sandbox.cwd.join("junit.xml"), NEXTEST_REPORT);
    let missing = include_str!("../testdata/runners/npm-missing-failed.txt");
    let filtered = include_str!("../testdata/runners/cargo-none-passed.txt");
    let ignored = include_str!("../testdata/runners/jest-failed.txt");

    for input in [
        failed(&sandbox.cwd, "npm test", 1, missing),
        failed(&sandbox.cwd, "python3 -m unittest", 5, ""),
        failed(&sandbox.cwd, "cd sub 2>/dev/null && cargo test", 1, ""),
        succeeded(&sandbox.cwd, "cargo test tyop", filtered),
        succeeded(&sandbox.cwd, "npm test", ignored),
    ] {
        silently_recorded(&sandbox, &input);
    }

    assert_eq!(runs(&server, "alpha"), Vec::<Value>::new());
}

#[test]
fn failure_the_server_does_not_count_still_makes_a_failed_run() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(
        &sandbox.cwd.join("junit.xml"),
        "<testsuites><testsuite name=\"s\" tests=\"1\"><failure message=\"setup\"/><testcase name=\"a\" classname=\"s\"/></testsuite></testsuites>",
    );

    silently_recorded(&sandbox, &succeeded(&sandbox.cwd, "jest | grep x", ""));

    let run = only_run(&server, "alpha");
    assert_eq!(data_of(&run)["result"], "failed");
    assert_eq!(data_of(&run)["counts"]["failed"], 0);
}

#[test]
fn refused_report_falls_back_to_the_verdict() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(&sandbox.cwd.join("junit.xml"), "<testsuites><failure");

    silently_recorded(
        &sandbox,
        &failed(&sandbox.cwd, "cargo test", 101, CARGO_FAILED),
    );

    let run = only_run(&server, "alpha");
    assert_eq!(data_of(&run)["result"], "failed");
    assert_eq!(data_of(&run)["counts"]["failed"], 1);
}

#[test]
fn refused_report_without_a_verdict_is_one_line_without_its_content() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(
        &sandbox.cwd.join("junit.xml"),
        "<testsuites><failure marker-in-report",
    );

    let outcome = recorded(&sandbox, &succeeded(&sandbox.cwd, "jest | grep x", ""));

    assert_eq!(
        outcome.stderr,
        "dedo hook: the server refused the test run (status 400)\n"
    );
    assert_eq!(runs(&server, "alpha"), Vec::<Value>::new());
}

fn capturing_server() -> (String, Receiver<String>) {
    scripted_server(&[])
}

fn scripted_server(first_statuses: &'static [u16]) -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut statuses = first_statuses.iter();
        for stream in listener.incoming() {
            let mut reader = BufReader::new(stream.unwrap());
            let mut length = 0;
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 2 {
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                line.clear();
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let status = statuses.next().unwrap_or(&200);
            write!(
                reader.get_mut(),
                "HTTP/1.1 {status} Scripted\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
            )
            .unwrap();
            sender.send(String::from_utf8(body).unwrap()).unwrap();
        }
    });
    (url, receiver)
}

#[test]
fn test_run_sends_no_assignment_and_no_output() {
    let (url, requests) = capturing_server();
    let sandbox = Sandbox::logged_in(&url, "ddr_token");
    let output = format!("marker-printed-by-the-test\n{CARGO_PASSED}");

    silently_recorded(
        &sandbox,
        &succeeded(
            &sandbox.cwd,
            "TOKEN=s3cret-value cargo test 2>err-file-name",
            &output,
        ),
    );

    let body = requests.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(body.contains("\"command\":\"cargo test\""), "{body}");
    for absent in [
        "TOKEN",
        "s3cret-value",
        "err-file-name",
        "marker-printed-by-the-test",
        "running ",
    ] {
        assert!(!body.contains(absent), "{absent}: {body}");
    }
}

fn two_projects(server: &Server) -> Sandbox {
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    server.project("beta", "~/other");
    fs::create_dir_all(sandbox.dirs.home.join("other")).unwrap();
    sandbox
}

#[test]
fn test_run_after_cd_lands_in_the_other_project() {
    let Some(server) = server() else { return };
    let sandbox = two_projects(&server);
    let other = sandbox.dirs.home.join("other");
    let absolute = format!("cd {} && cargo test", other.display());
    let cases = [
        (&sandbox.cwd, "cd ../other && cargo test"),
        (&other, "cd ../other && cargo test"),
        (&sandbox.cwd, "cd ~/other && cargo test"),
        (&sandbox.cwd, absolute.as_str()),
    ];

    for (cwd, command) in cases {
        silently_recorded(&sandbox, &succeeded(cwd, command, CARGO_PASSED));
    }

    assert_eq!(runs(&server, "beta").len(), cases.len());
    assert_eq!(runs(&server, "alpha"), Vec::<Value>::new());
}

#[test]
fn test_run_after_an_unknown_cd_is_not_recorded() {
    let Some(server) = server() else { return };
    let sandbox = two_projects(&server);

    for command in [
        "cd \"$DIR\" && cargo test",
        "cd missing && cargo test",
        "cd /missing/folder && cargo test",
    ] {
        silently_recorded(&sandbox, &succeeded(&sandbox.cwd, command, CARGO_PASSED));
    }

    assert_eq!(runs(&server, "alpha"), Vec::<Value>::new());
    assert_eq!(runs(&server, "beta"), Vec::<Value>::new());
}

#[test]
fn test_run_after_cd_to_the_parent_is_not_recorded() {
    let Some(server) = server() else { return };
    let sandbox = two_projects(&server);
    server.project("home", "~");

    silently_recorded(
        &sandbox,
        &succeeded(&sandbox.cwd, "cd .. && cargo test", CARGO_PASSED),
    );

    assert_eq!(runs(&server, "home"), Vec::<Value>::new());
    assert_eq!(runs(&server, "alpha"), Vec::<Value>::new());
}

#[test]
fn test_run_outside_projects_is_silent() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/elsewhere");
    let input = succeeded(&sandbox.cwd, "cargo test", CARGO_PASSED);

    silently_recorded(&sandbox, &input);
    server.project("beta", "~/work");
    server.project("gamma", "~/work");
    silently_recorded(&sandbox, &input);

    for project in ["alpha", "beta", "gamma"] {
        assert_eq!(runs(&server, project), Vec::<Value>::new());
    }
}

#[test]
fn background_command_is_not_recorded() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    let plain = succeeded(&sandbox.cwd, "cargo test", CARGO_PASSED);
    let mut sent_back = plain.clone();
    sent_back["tool_response"]["backgroundTaskId"] = json!("b1");
    let mut asked = plain.clone();
    asked["tool_input"]["run_in_background"] = json!(true);
    let mut interrupted = plain;
    interrupted["tool_response"]["interrupted"] = json!(true);
    let mut cancelled = failed(&sandbox.cwd, "cargo test", 101, CARGO_FAILED);
    cancelled["is_interrupt"] = json!(true);
    let ampersand = succeeded(&sandbox.cwd, "cargo test &", CARGO_PASSED);

    for input in [sent_back, asked, interrupted, cancelled, ampersand] {
        silently_recorded(&sandbox, &input);
    }

    assert_eq!(runs(&server, "alpha"), Vec::<Value>::new());
}

fn persisted(sandbox: &Sandbox, command: &str, shown: &str, file: &Path) -> Value {
    let mut input = succeeded(&sandbox.cwd, command, shown);
    input["tool_response"]["persistedOutputPath"] = json!(file.to_str().unwrap());
    input
}

#[test]
fn long_output_is_read_from_its_file() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    let file = sandbox.dirs.home.join("output.txt");
    fs::write(&file, CARGO_FAILED).unwrap();

    silently_recorded(
        &sandbox,
        &persisted(&sandbox, "cargo test 2>&1 | cat", "   Compiling", &file),
    );

    assert_eq!(data_of(&only_run(&server, "alpha"))["result"], "failed");
}

#[test]
fn long_output_without_its_file_is_not_a_pass() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    let oversized = sandbox.dirs.home.join("oversized.txt");
    let padding = "\n".repeat(16 * 1024 * 1024 + 1 - CARGO_PASSED.len());
    fs::write(&oversized, padding + CARGO_PASSED).unwrap();

    for file in [sandbox.dirs.home.join("missing.txt"), oversized] {
        silently_recorded(
            &sandbox,
            &persisted(&sandbox, "cargo test 2>&1 | cat", CARGO_PASSED, &file),
        );
    }

    assert_eq!(runs(&server, "alpha"), Vec::<Value>::new());
}

struct PanickingStore;

impl TokenStore for PanickingStore {
    fn get(&self, _: &str) -> Result<Option<Token>, StoreError> {
        panic!("the keyring was read")
    }

    fn set(&self, _: &str, _: &Token) -> Result<(), StoreError> {
        panic!("the keyring was written")
    }

    fn delete(&self, _: &str) -> Result<(), StoreError> {
        panic!("the keyring was written")
    }
}

#[test]
fn other_commands_need_no_keyring_and_no_server() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");

    for command in ["ls -la", "git commit -m \"run cargo test\"", "cargo build"] {
        for input in [
            succeeded(&sandbox.cwd, command, ""),
            failed(&sandbox.cwd, command, 1, ""),
        ] {
            let event = match input["hook_event_name"].as_str().unwrap() {
                "PostToolUseFailure" => "post-tool-use-failure",
                _ => "post-tool-use",
            };
            let outcome = sandbox.run_with(
                Arc::new(PanickingStore),
                &["hook", "claude-code", event],
                &input.to_string(),
            );

            assert_eq!(outcome.code, 0);
            assert_eq!(outcome.stdout, "");
            assert_eq!(outcome.stderr, "", "{command}");
        }
    }
}

#[test]
fn recording_can_be_turned_off() {
    let sandbox = Sandbox::new();
    sandbox.configure(
        &refused_server(),
        "ddr_token",
        "[test_runs]\nrecord = false\n",
    );

    silently_recorded(
        &sandbox,
        &succeeded(&sandbox.cwd, "cargo test", CARGO_PASSED),
    );
}

#[test]
fn configured_command_is_recorded() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    sandbox.configure(
        &server.url,
        &server.token,
        "[test_runs]\ncommands = [\"make e2e\"]\nreports = [\"out/e2e.xml\"]\n",
    );
    server.project("alpha", "~/work");
    write_report(&sandbox.cwd.join("out/e2e.xml"), NEXTEST_REPORT);

    silently_recorded(&sandbox, &succeeded(&sandbox.cwd, "make e2e | tail -1", ""));

    let run = only_run(&server, "alpha");
    assert_eq!(run["version"]["title"], "make e2e on local");
    assert_eq!(data_of(&run)["counts"]["failed"], 1);
}

#[test]
fn unreachable_server_is_one_line_on_stderr() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");
    let output = format!("marker-printed-by-the-test\n{CARGO_PASSED}");

    let outcome = recorded(&sandbox, &succeeded(&sandbox.cwd, "cargo test", &output));

    assert_eq!(outcome.stderr.lines().count(), 1, "{}", outcome.stderr);
    assert!(
        outcome.stderr.starts_with("dedo hook: "),
        "{}",
        outcome.stderr
    );
    assert!(!outcome.stderr.contains("marker"), "{}", outcome.stderr);
}

#[test]
fn write_and_edit_still_mark_documents() {
    for tool in ["Write", "Edit", "MultiEdit"] {
        let sandbox = Sandbox::new();
        repository(&sandbox.cwd, "git@example.test:org/app.git");
        let plan = sandbox.cwd.join("docs/superpowers/plans/a.md");
        fs::create_dir_all(plan.parent().unwrap()).unwrap();
        fs::write(&plan, "# A").unwrap();
        let mut input = fixture("post-tool-use", None);
        input["tool_name"] = json!(tool);
        input["cwd"] = json!(sandbox.cwd.to_str().unwrap());
        input["tool_input"]["file_path"] = json!(plan.to_str().unwrap());

        silently_recorded(&sandbox, &input);

        let pending = fs::read_to_string(sandbox.dirs.state.join("sync/pending.json")).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<PathBuf>>(&pending).unwrap(),
            vec![sandbox.cwd.clone()],
            "{tool}"
        );
    }
}

#[test]
fn plugin_hooks_record_test_runs() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin/hooks/hooks.json");
    let plugin: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    let sandbox = Sandbox::new();

    for (event, command) in [
        ("PostToolUse", "dedo hook claude-code post-tool-use"),
        (
            "PostToolUseFailure",
            "dedo hook claude-code post-tool-use-failure",
        ),
    ] {
        let entry = plugin["hooks"][event]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["matcher"] == "Bash")
            .unwrap_or_else(|| panic!("no Bash entry for {event}"));
        assert_eq!(
            entry["hooks"],
            json!([{"type": "command", "command": command, "async": true, "timeout": 10}])
        );
    }
    let commands = plugin["hooks"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|entries| entries.as_array().unwrap())
        .flat_map(|entry| entry["hooks"].as_array().unwrap())
        .map(|hook| hook["command"].as_str().unwrap());
    for command in commands {
        let name = command.strip_prefix("dedo hook claude-code ").unwrap();
        let outcome = sandbox.run(&["hook", "claude-code", name], "{}");

        assert_eq!(outcome.code, 0, "{command}: {}", outcome.stderr);
    }
}

#[test]
fn clean_report_never_passes_a_run_the_output_cannot_vouch_for() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(&sandbox.cwd.join("junit.xml"), CLEAN_REPORT);
    let cases = [
        (
            "make test 2>&1 | tail -5",
            include_str!("../testdata/runners/make-failed.txt"),
        ),
        (
            "pytest --cov=mod --cov-fail-under=90 --junitxml=junit.xml 2>&1 | tail -15",
            include_str!("../testdata/runners/pytest-coverage-failed.txt"),
        ),
        (
            "jest 2>&1 | tail -20",
            include_str!("../testdata/runners/jest-coverage-failed.txt"),
        ),
        (
            "vitest run --outputFile=junit.xml 2>&1 | tail -30",
            include_str!("../testdata/runners/vitest-teardown-failed.txt"),
        ),
        (
            "./e2e.sh && cargo test 2>&1 | grep Compiling",
            "   Compiling sample v0.1.0",
        ),
    ];

    for (command, output) in cases {
        silently_recorded(&sandbox, &succeeded(&sandbox.cwd, command, output));

        let passed: Vec<Value> = runs(&server, "alpha")
            .into_iter()
            .filter(|run| data_of(run)["result"] == "passed")
            .collect();
        assert_eq!(passed, Vec::<Value>::new(), "{command}");
    }
}

#[test]
fn report_of_another_suite_leaves_a_passed_run_as_it_is() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(&sandbox.cwd.join("junit.xml"), NEXTEST_REPORT);
    write_report(&sandbox.cwd.join("reports/junit.xml"), NEXTEST_REPORT);
    let output = include_str!("../testdata/runners/jest-passed.txt");

    silently_recorded(&sandbox, &succeeded(&sandbox.cwd, "jest", output));
    write_report(&sandbox.cwd.join("junit.xml"), CLEAN_REPORT);
    fs::remove_file(sandbox.cwd.join("reports/junit.xml")).unwrap();
    silently_recorded(&sandbox, &succeeded(&sandbox.cwd, "jest", output));

    let found = runs(&server, "alpha");
    assert_eq!(found.len(), 2);
    for run in &found {
        assert_eq!(data_of(run)["result"], "passed");
        assert_eq!(data_of(run)["cases"], json!([]));
        assert!(
            data_of(run)["counts"]["passed"].as_u64().unwrap() > 1,
            "{run}"
        );
    }
}

#[test]
fn failure_printed_by_a_passing_test_is_no_failure_in_the_report() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    write_report(
        &sandbox.cwd.join("junit.xml"),
        "<testsuites><testsuite name=\"s\" tests=\"1\"><testcase name=\"a\" classname=\"s\"><system-out><![CDATA[<failure message=\"x\">]]></system-out></testcase></testsuite></testsuites>",
    );

    silently_recorded(&sandbox, &succeeded(&sandbox.cwd, "jest | grep x", ""));

    assert_eq!(runs(&server, "alpha"), Vec::<Value>::new());
}

#[test]
fn cd_that_failed_in_the_folder_already_entered_is_not_recorded() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    let inside = sandbox.cwd.join("crates/cli");
    fs::create_dir_all(&inside).unwrap();

    for message in [
        "bash: line 1: cd: crates/cli: No such file or directory",
        "(eval):cd:1: no such file or directory: crates/cli",
    ] {
        silently_recorded(
            &sandbox,
            &failed(&inside, "cd crates/cli && npm test", 1, message),
        );
    }

    assert_eq!(runs(&server, "alpha"), Vec::<Value>::new());
}

#[test]
fn test_run_in_the_folder_the_cd_already_entered_is_recorded() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    let inside = sandbox.cwd.join("sub");
    fs::create_dir_all(&inside).unwrap();

    silently_recorded(
        &sandbox,
        &succeeded(&inside, "cd sub && cargo test", CARGO_PASSED),
    );
    let printing = format!("bash: line 1: cd: x: No such file or directory\n{CARGO_FAILED}");
    silently_recorded(
        &sandbox,
        &failed(&inside, "cd sub && cargo test", 101, &printing),
    );

    let mut results: Vec<String> = runs(&server, "alpha")
        .iter()
        .map(|run| data_of(run)["result"].to_string())
        .collect();
    results.sort();
    assert_eq!(results, ["\"failed\"", "\"passed\""]);
}

#[test]
fn duration_out_of_range_is_one_line_on_stderr() {
    let sandbox = Sandbox::logged_in(&refused_server(), "ddr_token");
    let mut input = succeeded(&sandbox.cwd, "cargo test", CARGO_PASSED);
    input["duration_ms"] = json!(u64::MAX);

    let outcome = recorded(&sandbox, &input);

    assert_eq!(
        outcome.stderr,
        "dedo hook: the duration of the command is out of range\n"
    );
}

#[test]
fn line_break_in_an_argument_stays_out_of_the_title() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");

    silently_recorded(
        &sandbox,
        &failed(
            &sandbox.cwd,
            "pytest -k \"a or\n b\"",
            1,
            include_str!("../testdata/runners/pytest-failed.txt"),
        ),
    );

    let run = only_run(&server, "alpha");
    assert_eq!(data_of(&run)["command"], "pytest -k \"a or b\"");
    assert_eq!(run["version"]["title"], "pytest -k \"a or b\" on local");
}

#[test]
fn report_is_looked_for_where_a_linked_folder_really_is() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    server.project("alpha", "~/work");
    let elsewhere = sandbox.dirs.home.join("elsewhere");
    fs::create_dir_all(elsewhere.join(".git")).unwrap();
    fs::create_dir_all(elsewhere.join("member")).unwrap();
    write_report(&elsewhere.join("junit.xml"), NEXTEST_REPORT);
    let link = sandbox.cwd.join("link");
    std::os::unix::fs::symlink(elsewhere.join("member"), &link).unwrap();

    silently_recorded(&sandbox, &succeeded(&link, "jest | grep x", ""));

    assert_eq!(data_of(&only_run(&server, "alpha"))["result"], "failed");
}

#[test]
fn report_too_large_for_the_request_is_left_out() {
    let (url, requests) = scripted_server(&[413]);
    let sandbox = Sandbox::logged_in(&url, "ddr_token");
    write_report(&sandbox.cwd.join("junit.xml"), NEXTEST_REPORT);

    silently_recorded(
        &sandbox,
        &failed(&sandbox.cwd, "cargo test", 101, CARGO_FAILED),
    );

    let first = requests.recv_timeout(Duration::from_secs(5)).unwrap();
    let second: Value =
        serde_json::from_str(&requests.recv_timeout(Duration::from_secs(5)).unwrap()).unwrap();
    assert!(first.contains("\"junit_xml\""), "{first}");
    assert_eq!(second.get("junit_xml"), None);
    assert_eq!(second["data"]["result"], "failed");
}
