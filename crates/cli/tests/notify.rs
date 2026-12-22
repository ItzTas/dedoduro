mod support;

use dedoduro_cli::{
    Desktop, DesktopError, Scheduled, Services, Streams, Systemctl, TimerError, Timers, Urgency,
    WallClock,
};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use support::{Outcome, Sandbox, Server, server};
use time::{OffsetDateTime, PrimitiveDateTime, Time};

const NOW: i64 = 1_797_328_800;
const DEAD_SERVER: &str = "http://127.0.0.1:9";

struct TimerCall {
    unit: String,
    at: OffsetDateTime,
    args: Vec<String>,
    outcome: Scheduled,
}

struct Recorder {
    timers: RefCell<Vec<TimerCall>>,
    shown: RefCell<Vec<(String, String, Urgency)>>,
    systemctl: RefCell<Vec<Vec<String>>>,
    local: Cell<Time>,
}

impl Recorder {
    fn new() -> Self {
        Self {
            timers: RefCell::default(),
            shown: RefCell::default(),
            systemctl: RefCell::default(),
            local: Cell::new(Time::from_hms(12, 0, 0).unwrap()),
        }
    }

    fn at_local(&self, hour: u8, minute: u8) {
        self.local.set(Time::from_hms(hour, minute, 0).unwrap());
    }

    fn units(&self) -> Vec<String> {
        self.timers
            .borrow()
            .iter()
            .map(|call| call.unit.clone())
            .collect()
    }

    fn outcomes(&self) -> Vec<Scheduled> {
        self.timers
            .borrow()
            .iter()
            .map(|call| call.outcome)
            .collect()
    }

    fn popups(&self) -> Vec<String> {
        self.shown
            .borrow()
            .iter()
            .map(|(title, ..)| title.clone())
            .collect()
    }
}

impl Timers for Recorder {
    fn schedule(
        &self,
        unit: &str,
        at: OffsetDateTime,
        args: &[String],
    ) -> Result<Scheduled, TimerError> {
        let seen: HashSet<String> = self.units().into_iter().collect();
        let outcome = if seen.contains(unit) {
            Scheduled::AlreadyThere
        } else {
            Scheduled::Created
        };
        self.timers.borrow_mut().push(TimerCall {
            unit: unit.to_owned(),
            at,
            args: args.to_vec(),
            outcome,
        });
        Ok(outcome)
    }
}

impl Desktop for Recorder {
    fn show(&self, title: &str, body: &str, urgency: Urgency) -> Result<(), DesktopError> {
        self.shown
            .borrow_mut()
            .push((title.to_owned(), body.to_owned(), urgency));
        Ok(())
    }
}

impl Systemctl for Recorder {
    fn run(&self, args: &[&str]) -> io::Result<()> {
        self.systemctl
            .borrow_mut()
            .push(args.iter().map(|arg| (*arg).to_owned()).collect());
        Ok(())
    }
}

impl WallClock for Recorder {
    fn utc(&self) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(NOW).unwrap()
    }

    fn local_time(&self) -> Time {
        self.local.get()
    }

    fn local(&self, at: OffsetDateTime) -> PrimitiveDateTime {
        PrimitiveDateTime::new(at.date(), at.time())
    }
}

fn notify(sandbox: &Sandbox, recorder: &Recorder, arguments: &[&str]) -> Outcome {
    let services = Services {
        timers: recorder,
        desktop: recorder,
        systemctl: recorder,
        clock: recorder,
        executable: PathBuf::from("/usr/bin/dedo"),
    };
    let context = dedoduro_cli::Context {
        dirs: &sandbox.dirs,
        store: sandbox.store.clone(),
        opener: &sandbox.opener,
        notify: &services,
        cwd: sandbox.cwd.clone(),
        interactive: false,
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = dedoduro_cli::run(
        std::iter::once("dedo").chain(arguments.iter().copied()),
        &context,
        &mut Streams {
            stdin: &mut Cursor::new(Vec::new()),
            stdout: &mut stdout,
            stderr: &mut stderr,
        },
    );
    Outcome {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    }
}

fn refresh(sandbox: &Sandbox, recorder: &Recorder) -> Outcome {
    let outcome = notify(sandbox, recorder, &["notify"]);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    outcome
}

fn fire(sandbox: &Sandbox, recorder: &Recorder, id: &str, at: i64) -> Outcome {
    let outcome = notify(sandbox, recorder, &["notify", "fire", id, &at.to_string()]);
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    outcome
}

fn reminder(server: &Server, title: &str, at: &str, who: &str) -> String {
    let added = server.post(
        "/api/v1/add",
        json!({
            "kind": "reminder", "project": "none", "title": title,
            "data": {"at": at, "who": who}
        }),
    );
    added["id"].as_str().unwrap().to_owned()
}

fn lines(sandbox: &Sandbox, file: &str) -> Vec<Value> {
    fs::read_to_string(sandbox.dirs.state.join(file))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn inbox(sandbox: &Sandbox) -> Vec<Value> {
    lines(sandbox, "inbox.jsonl")
}

fn unit_for(id: &str, at: i64) -> String {
    let hex: String = id.chars().filter(|c| *c != '-').take(12).collect();
    format!("dedoduro-reminder-{hex}-{at}")
}

fn mark_delivered(server: &Server, id: &str, at: &str, channel: &str) -> Value {
    server.post(
        "/api/v1/notify/delivered",
        json!({"reminder": id, "occurrence": at, "channel": channel}),
    )
}

#[test]
fn refresh_schedules_one_timer_per_occurrence() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let recorder = Recorder::new();
    let first = reminder(&server, "check CI", "2026-12-15T10:05:00Z", "agent");
    let second = reminder(&server, "renew cert", "2026-12-15T10:20:00Z", "owner");
    reminder(&server, "much later", "2026-12-15T12:00:00Z", "owner");

    let outcome = refresh(&sandbox, &recorder);

    let timers = recorder.timers.borrow();
    assert_eq!(timers.len(), 2);
    assert_eq!(timers[0].unit, unit_for(&first, NOW + 300));
    assert_eq!(timers[0].at.unix_timestamp(), NOW + 300);
    assert_eq!(
        timers[0].args,
        ["notify", "fire", &first, &(NOW + 300).to_string()]
    );
    assert_eq!(timers[1].unit, unit_for(&second, NOW + 1200));
    assert_eq!(
        outcome.stdout,
        "scheduled 2 timers, fired 0 missed reminders\n"
    );
    assert!(inbox(&sandbox).is_empty());
    assert!(recorder.popups().is_empty());
}

#[test]
fn refresh_is_idempotent() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let recorder = Recorder::new();
    let id = reminder(&server, "check CI", "2026-12-15T10:05:00Z", "agent");

    refresh(&sandbox, &recorder);
    refresh(&sandbox, &recorder);
    server.advance(300);
    fire(&sandbox, &recorder, &id, NOW + 300);
    fire(&sandbox, &recorder, &id, NOW + 300);

    assert_eq!(
        recorder.outcomes(),
        [Scheduled::Created, Scheduled::AlreadyThere]
    );
    assert_eq!(recorder.units(), vec![unit_for(&id, NOW + 300); 2]);
    assert_eq!(inbox(&sandbox).len(), 1);
}

#[test]
fn missed_occurrence_fires_at_refresh() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let recorder = Recorder::new();
    let id = reminder(&server, "renew cert", "2026-12-15T09:00:00Z", "owner");

    let outcome = refresh(&sandbox, &recorder);
    refresh(&sandbox, &recorder);

    assert_eq!(
        outcome.stdout,
        "scheduled 0 timers, fired 1 missed reminders\n"
    );
    assert!(recorder.timers.borrow().is_empty());
    assert_eq!(recorder.popups(), ["renew cert"]);
    let written = inbox(&sandbox);
    assert_eq!(written.len(), 1);
    assert_eq!(
        written[0],
        json!({
            "reminder": id,
            "occurrence": "2026-12-15T09:00:00Z",
            "project": null,
            "project_name": null,
            "title": "renew cert",
            "who": "owner",
            "fired_at": "2026-12-15T10:00:00Z"
        })
    );
}

#[test]
fn delivered_occurrence_is_not_repeated() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let recorder = Recorder::new();
    let id = reminder(&server, "renew cert", "2026-12-15T09:00:00Z", "owner");
    mark_delivered(&server, &id, "2026-12-15T09:00:00Z", "desktop");
    mark_delivered(&server, &id, "2026-12-15T09:00:00Z", "inbox");

    let outcome = refresh(&sandbox, &recorder);

    assert_eq!(
        outcome.stdout,
        "scheduled 0 timers, fired 0 missed reminders\n"
    );
    assert!(recorder.timers.borrow().is_empty());
    assert!(recorder.popups().is_empty());
    assert!(inbox(&sandbox).is_empty());
}

#[test]
fn snoozed_reminder_drops_stale_timer() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let recorder = Recorder::new();
    let snoozed = reminder(&server, "check CI", "2026-12-15T10:05:00Z", "owner");
    let finished = reminder(&server, "ping", "2026-12-15T10:06:00Z", "owner");
    refresh(&sandbox, &recorder);
    for (id, patch) in [
        (
            &snoozed,
            json!({"data": {"at": "2026-12-15T10:30:00Z", "who": "owner"}}),
        ),
        (&finished, json!({"status": "done"})),
    ] {
        let current = server.post("/api/v1/get", json!({"id": id}));
        let mut edit = patch;
        edit["id"] = json!(id);
        edit["base_version"] = current["version"]["id"].clone();
        server.post("/api/v1/edit", edit);
    }
    server.advance(400);

    let first = fire(&sandbox, &recorder, &snoozed, NOW + 300);
    let second = fire(&sandbox, &recorder, &finished, NOW + 360);

    assert!(first.stdout.contains("changed since it was scheduled"));
    assert!(second.stdout.contains("changed since it was scheduled"));
    assert!(recorder.popups().is_empty());
    assert!(inbox(&sandbox).is_empty());
}

#[test]
fn fire_works_offline_from_cache() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let recorder = Recorder::new();
    let id = reminder(&server, "check CI", "2026-12-15T10:05:00Z", "agent");
    refresh(&sandbox, &recorder);
    sandbox.configure(DEAD_SERVER, &server.token, "");

    fire(&sandbox, &recorder, &id, NOW + 300);

    assert_eq!(inbox(&sandbox).len(), 1);
    let queued = lines(&sandbox, "deliveries.jsonl");
    assert_eq!(
        queued,
        [json!({"reminder": id, "occurrence": "2026-12-15T10:05:00Z", "channel": "inbox"})]
    );
    sandbox.configure(&server.url, &server.token, "");
    server.advance(300);
    refresh(&sandbox, &recorder);
    assert!(lines(&sandbox, "deliveries.jsonl").is_empty());
    assert_eq!(inbox(&sandbox).len(), 1);
    let again = mark_delivered(&server, &id, "2026-12-15T10:05:00Z", "inbox");
    assert_eq!(again["new"], false);
}

#[test]
fn refresh_fails_and_keeps_state_when_the_server_is_down() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let recorder = Recorder::new();
    reminder(&server, "check CI", "2026-12-15T10:05:00Z", "agent");
    refresh(&sandbox, &recorder);
    let cached = fs::read(sandbox.dirs.cache.join("notify/schedule.json")).unwrap();
    sandbox.configure(DEAD_SERVER, &server.token, "");

    let outcome = notify(&sandbox, &recorder, &["notify"]);

    assert_eq!(outcome.code, 1);
    assert!(outcome.stderr.contains("cannot reach the server"));
    assert_eq!(recorder.timers.borrow().len(), 1);
    assert_eq!(
        fs::read(sandbox.dirs.cache.join("notify/schedule.json")).unwrap(),
        cached
    );
}

#[test]
fn quiet_hours_hold_the_popup_until_after() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    sandbox.configure(
        &server.url,
        &server.token,
        "[notify]\nquiet_hours = \"22:00-08:00\"\n",
    );
    let recorder = Recorder::new();
    reminder(&server, "renew cert", "2026-12-15T09:00:00Z", "owner");

    recorder.at_local(23, 0);
    refresh(&sandbox, &recorder);
    let during = (inbox(&sandbox).len(), recorder.popups());
    recorder.at_local(8, 5);
    refresh(&sandbox, &recorder);
    refresh(&sandbox, &recorder);

    assert_eq!(during, (1, Vec::new()));
    assert_eq!(inbox(&sandbox).len(), 1);
    assert_eq!(recorder.popups(), ["renew cert"]);
}

#[test]
fn desktop_only_for_configured_who() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let recorder = Recorder::new();
    reminder(&server, "for agents", "2026-12-15T09:00:00Z", "agent");
    reminder(&server, "for me", "2026-12-15T09:01:00Z", "owner");
    reminder(&server, "for all", "2026-12-15T09:02:00Z", "anyone");

    refresh(&sandbox, &recorder);

    assert_eq!(recorder.popups(), ["for me", "for all"]);
    assert_eq!(inbox(&sandbox).len(), 3);
}

#[test]
fn disabled_channels_stay_silent() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    sandbox.configure(
        &server.url,
        &server.token,
        "[notify]\ndesktop = false\nurgency = \"critical\"\n",
    );
    let recorder = Recorder::new();
    reminder(&server, "renew cert", "2026-12-15T09:00:00Z", "owner");

    refresh(&sandbox, &recorder);
    refresh(&sandbox, &recorder);

    assert!(recorder.popups().is_empty());
    assert_eq!(inbox(&sandbox).len(), 1);
}

#[test]
fn popup_uses_the_configured_urgency_and_project_name() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    sandbox.configure(&server.url, &server.token, "[notify]\nurgency = \"low\"\n");
    let recorder = Recorder::new();
    let project = server.project("alpha", "~/alpha");
    server.post(
        "/api/v1/add",
        json!({
            "kind": "reminder", "project": project, "title": "check CI",
            "data": {"at": "2026-12-15T09:00:00Z", "who": "owner"}
        }),
    );

    refresh(&sandbox, &recorder);

    assert_eq!(
        *recorder.shown.borrow(),
        [("check CI".to_owned(), "alpha".to_owned(), Urgency::Low)]
    );
    assert_eq!(inbox(&sandbox)[0]["project_name"], "alpha");
}

#[test]
fn install_writes_units_with_interval() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    sandbox.configure(
        &server.url,
        &server.token,
        "[notify]\ninterval_minutes = 20\n",
    );
    let recorder = Recorder::new();

    let outcome = notify(&sandbox, &recorder, &["notify", "install"]);

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    let units = sandbox.dirs.systemd_user.clone();
    assert_eq!(
        fs::read_to_string(units.join("dedoduro-notify.service")).unwrap(),
        "[Unit]\nDescription=Refresh the dedoduro reminder timers\n\n[Service]\nType=oneshot\nExecStart=/usr/bin/dedo notify\n"
    );
    assert_eq!(
        fs::read_to_string(units.join("dedoduro-notify.timer")).unwrap(),
        "[Unit]\nDescription=Refresh the dedoduro reminder timers every 20 minutes\n\n[Timer]\nOnBootSec=1min\nOnUnitActiveSec=20min\nPersistent=true\n\n[Install]\nWantedBy=timers.target\n"
    );
    assert_eq!(
        *recorder.systemctl.borrow(),
        [
            vec!["--user", "daemon-reload"],
            vec!["--user", "enable", "--now", "dedoduro-notify.timer"]
        ]
    );
    assert!(outcome.stdout.contains("dedoduro-notify.timer"));
    assert!(
        outcome
            .stdout
            .contains("ran systemctl --user enable --now dedoduro-notify.timer")
    );
}

#[test]
fn uninstall_removes_units() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let recorder = Recorder::new();
    notify(&sandbox, &recorder, &["notify", "install"]);
    recorder.systemctl.borrow_mut().clear();

    let outcome = notify(&sandbox, &recorder, &["notify", "uninstall"]);

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(
        !sandbox
            .dirs
            .systemd_user
            .join("dedoduro-notify.timer")
            .exists()
    );
    assert!(
        !sandbox
            .dirs
            .systemd_user
            .join("dedoduro-notify.service")
            .exists()
    );
    assert_eq!(
        *recorder.systemctl.borrow(),
        [
            vec!["--user", "disable", "--now", "dedoduro-notify.timer"],
            vec!["--user", "daemon-reload"]
        ]
    );
}

#[test]
fn notify_asks_for_a_login_first() {
    let sandbox = Sandbox::new();

    let refreshed = sandbox.run(&["notify"], "");
    let fired = sandbox.run(
        &[
            "notify",
            "fire",
            "01939a4e-7b2c-7000-8000-0000000000aa",
            "1",
        ],
        "",
    );

    for outcome in [refreshed, fired] {
        assert_eq!(outcome.code, 1);
        assert_eq!(outcome.stderr, "dedo: not logged in; run dedo login\n");
    }
}

#[test]
fn fire_reports_a_corrupt_cache() {
    let sandbox = Sandbox::logged_in(DEAD_SERVER, "token");
    let recorder = Recorder::new();
    let cache = sandbox.dirs.cache.join("notify/schedule.json");
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    fs::write(&cache, "not json").unwrap();

    let outcome = notify(
        &sandbox,
        &recorder,
        &[
            "notify",
            "fire",
            "01939a4e-7b2c-7000-8000-0000000000aa",
            "1",
        ],
    );

    assert_eq!(outcome.code, 1);
    assert!(
        outcome
            .stderr
            .starts_with(&format!("dedo: cannot parse {}: ", cache.display())),
        "{}",
        outcome.stderr
    );
    assert!(recorder.popups().is_empty());
    assert!(inbox(&sandbox).is_empty());
}

fn unavailable_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut received = Vec::new();
            let mut chunk = [0_u8; 4096];
            while !received.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => received.extend_from_slice(&chunk[..count]),
                }
            }
            let head = String::from_utf8_lossy(&received).to_lowercase();
            let length: usize = head
                .split("content-length:")
                .nth(1)
                .and_then(|rest| rest.split("\r\n").next())
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(0);
            let body_start = received
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
                .map_or(received.len(), |at| at + 4);
            let mut remaining = length.saturating_sub(received.len() - body_start);
            while remaining > 0 {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => remaining = remaining.saturating_sub(count),
                }
            }
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    url
}

#[test]
fn fire_falls_back_when_server_errors() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let recorder = Recorder::new();
    let id = reminder(&server, "check CI", "2026-12-15T10:05:00Z", "agent");
    refresh(&sandbox, &recorder);
    let failing = unavailable_server();
    sandbox.configure(&failing, &server.token, "");

    fire(&sandbox, &recorder, &id, NOW + 300);
    let refused = notify(&sandbox, &recorder, &["notify"]);

    assert_eq!(inbox(&sandbox).len(), 1);
    assert_eq!(refused.code, 1);
    assert_eq!(lines(&sandbox, "deliveries.jsonl").len(), 1);
    sandbox.configure(&server.url, &server.token, "");
    server.advance(300);
    refresh(&sandbox, &recorder);
    assert!(lines(&sandbox, "deliveries.jsonl").is_empty());
    assert_eq!(inbox(&sandbox).len(), 1);
    let again = mark_delivered(&server, &id, "2026-12-15T10:05:00Z", "inbox");
    assert_eq!(again["new"], false);
}

#[test]
fn fire_for_deleted_reminder_shows_nothing() {
    let Some(server) = server() else { return };
    let sandbox = server.sandbox();
    let recorder = Recorder::new();
    let gone = "01939a4e-7b2c-7000-8000-0000000000aa";
    let cache = sandbox.dirs.cache.join("notify/schedule.json");
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    fs::write(
        cache,
        json!({
            "now": "2026-12-15T10:00:00Z",
            "occurrences": [{
                "reminder": gone, "occurrence": "2026-12-15T10:05:00Z", "project": null,
                "title": "check CI", "who": "owner", "delivered": []
            }]
        })
        .to_string(),
    )
    .unwrap();

    let outcome = fire(&sandbox, &recorder, gone, NOW + 300);

    assert!(outcome.stdout.contains("changed since it was scheduled"));
    assert!(recorder.popups().is_empty());
    assert!(inbox(&sandbox).is_empty());
    assert!(lines(&sandbox, "deliveries.jsonl").is_empty());
}
