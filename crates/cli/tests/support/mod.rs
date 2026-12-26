use dedoduro_cli::{
    Context, Desktop, DesktopError, Dirs, MemoryStore, Opener, Scheduled, Services, Streams,
    Systemctl, Terminal, TimerError, Timers, Token, TokenStore, Urgency, WallClock, run,
};
use dedoduro_core::clock::Clock;
use dedoduro_core::migration::migrate;
use dedoduro_test_support::TestDb;
use dedodurod::admin;
use dedodurod::app::{AppState, router};
use dedodurod::storage::Storage;
use serde_json::Value;
use std::cell::RefCell;
use std::fs;
use std::io::{self, BufRead, Cursor};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use tempfile::TempDir;
use time::{OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};
use tokio::runtime::{Builder, Runtime};

const START: i64 = 1_797_328_800;

pub struct Outcome {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Default)]
pub struct Recorder {
    pub opened: RefCell<Vec<String>>,
}

impl Opener for Recorder {
    fn open(&self, url: &str) -> io::Result<()> {
        self.opened.borrow_mut().push(url.to_owned());
        Ok(())
    }
}

struct NoTimers;

impl Timers for NoTimers {
    fn schedule(
        &self,
        _unit: &str,
        _at: OffsetDateTime,
        _args: &[String],
    ) -> Result<Scheduled, TimerError> {
        Ok(Scheduled::Created)
    }
}

struct NoDesktop;

impl Desktop for NoDesktop {
    fn show(&self, _title: &str, _body: &str, _urgency: Urgency) -> Result<(), DesktopError> {
        Ok(())
    }
}

struct NoSystemctl;

impl Systemctl for NoSystemctl {
    fn run(&self, _args: &[&str]) -> io::Result<()> {
        Ok(())
    }
}

struct MiddayClock;

impl WallClock for MiddayClock {
    fn utc(&self) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(START).unwrap()
    }

    fn local_time(&self) -> Time {
        Time::from_hms(12, 0, 0).unwrap()
    }

    fn local(&self, at: OffsetDateTime) -> PrimitiveDateTime {
        let local = at.to_offset(UtcOffset::from_hms(-3, 0, 0).unwrap());
        PrimitiveDateTime::new(local.date(), local.time())
    }
}

pub struct Sandbox {
    _temp: TempDir,
    pub dirs: Dirs,
    pub store: Arc<MemoryStore>,
    pub opener: Recorder,
    pub cwd: PathBuf,
}

impl Sandbox {
    pub fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        let cwd = home.join("work");
        fs::create_dir_all(&cwd).unwrap();
        let dirs = Dirs {
            config: home.join(".config/dedoduro"),
            cache: home.join(".cache/dedoduro"),
            state: home.join(".local/state/dedoduro"),
            systemd_user: home.join(".config/systemd/user"),
            home,
        };
        Self {
            _temp: temp,
            dirs,
            store: Arc::new(MemoryStore::default()),
            opener: Recorder::default(),
            cwd,
        }
    }

    pub fn logged_in(server: &str, token: &str) -> Self {
        let sandbox = Self::new();
        sandbox.configure(server, token, "");
        sandbox
    }

    pub fn configure(&self, server: &str, token: &str, extra: &str) {
        fs::create_dir_all(&self.dirs.config).unwrap();
        fs::write(
            self.dirs.config.join("config.toml"),
            format!("server = \"{server}\"\n{extra}"),
        )
        .unwrap();
        self.store
            .set(server, &Token::new(token.to_owned()))
            .unwrap();
    }

    pub fn run(&self, arguments: &[&str], stdin: &str) -> Outcome {
        self.run_with(self.store.clone(), arguments, stdin)
    }

    pub fn run_with(
        &self,
        store: Arc<dyn TokenStore + Send + Sync>,
        arguments: &[&str],
        stdin: &str,
    ) -> Outcome {
        let mut input = Cursor::new(stdin.as_bytes().to_vec());
        self.execute(store, arguments, &mut input, None)
    }

    pub fn execute(
        &self,
        store: Arc<dyn TokenStore + Send + Sync>,
        arguments: &[&str],
        input: &mut dyn BufRead,
        terminal: Option<&dyn Terminal>,
    ) -> Outcome {
        let services = Services {
            timers: &NoTimers,
            desktop: &NoDesktop,
            systemctl: &NoSystemctl,
            clock: &MiddayClock,
            executable: PathBuf::from("/usr/bin/dedo"),
        };
        let context = Context {
            dirs: &self.dirs,
            store,
            opener: &self.opener,
            notify: &services,
            cwd: self.cwd.clone(),
            terminal,
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = run(
            std::iter::once("dedo").chain(arguments.iter().copied()),
            &context,
            &mut Streams {
                stdin: input,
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
}

pub struct Server {
    _runtime: Runtime,
    pub url: String,
    pub token: String,
    elapsed: Arc<AtomicI64>,
    _db: TestDb,
}

pub fn server() -> Option<Server> {
    server_with(Some(Storage::memory()))
}

pub fn server_with(storage: Option<Storage>) -> Option<Server> {
    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let elapsed = Arc::new(AtomicI64::new(0));
    let ticking = elapsed.clone();
    let clock: Clock = Arc::new(move || {
        OffsetDateTime::from_unix_timestamp(START + ticking.load(Ordering::SeqCst)).unwrap()
    });
    let (db, url, token) = runtime.block_on(async {
        let db = dedoduro_test_support::database().await?;
        migrate(db.connection()).await.unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = router(
            AppState::new(clock.clone(), db.connection().clone(), url.parse().unwrap())
                .with_storage(storage),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });
        let token = admin::create_token(db.connection(), &clock, "laptop")
            .await
            .unwrap();
        Some((db, url, token.expose().to_owned()))
    })?;
    Some(Server {
        _runtime: runtime,
        url,
        token,
        elapsed,
        _db: db,
    })
}

impl Server {
    pub fn advance(&self, seconds: i64) {
        self.elapsed.fetch_add(seconds, Ordering::SeqCst);
    }

    pub fn sandbox(&self) -> Sandbox {
        Sandbox::logged_in(&self.url, &self.token)
    }

    pub fn post(&self, path: &str, body: Value) -> Value {
        let answer = reqwest::blocking::Client::new()
            .post(format!("{}{path}", self.url))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .unwrap();
        let status = answer.status();
        let text = answer.text().unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str(&text).unwrap()
    }

    pub fn project(&self, title: &str, folder: &str) -> String {
        let added = self.post(
            "/api/v1/add",
            serde_json::json!({
                "kind": "project",
                "title": title,
                "data": {"status_line": format!("{title} in progress")},
                "refs": [{"kind": "path", "value": folder}]
            }),
        );
        added["id"].as_str().unwrap().to_owned()
    }
}
