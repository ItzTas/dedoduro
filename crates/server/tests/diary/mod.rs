use dedoduro_core::archive::{self, Group};
use dedoduro_core::clock::Clock;
use dedoduro_core::files::{UploadRequest, lower_hex, object_key};
use dedoduro_core::ids::{RecordId, TokenId, VersionId};
use dedoduro_core::migration::migrate;
use dedoduro_core::model::{Author, CallContext, NewRecord, ProjectArg};
use dedoduro_core::pending::{Action, Approver};
use dedoduro_core::schedule::TimeZone;
use dedoduro_core::secret::Secret;
use dedoduro_core::store::{Store, StoreConfig};
use dedoduro_test_support::TestDb;
use dedodurod::archive::seal::{Keys, generate};
use dedodurod::archive::{Archive, Pushed, RunError};
use dedodurod::config::ArchiveConfig;
use dedodurod::storage::Storage;
use dedodurod_test_support::github::{FakeGitHub, REPOSITORY, TOKEN};
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use time::OffsetDateTime;
use time::macros::{datetime, time};

pub const START: OffsetDateTime = datetime!(2026-11-10 10:00 UTC);
pub const LATER: OffsetDateTime = datetime!(2026-12-15 10:00 UTC);
pub const LIMIT: u64 = 1_000_000;
pub const TOKEN_LABEL: &str = "owner-laptop-label";
pub const TOKEN_ID: &str = "01939a4e-0000-7000-8000-000000000001";

#[derive(Clone)]
pub struct Secrets {
    pub identity: String,
    pub recovery: String,
}

pub fn recipient() -> String {
    let file = generate();
    file.expose()
        .lines()
        .find_map(|line| line.strip_prefix("# public key: "))
        .unwrap()
        .to_owned()
}

pub fn secrets() -> Secrets {
    Secrets {
        identity: generate().expose().to_owned(),
        recovery: recipient(),
    }
}

impl Secrets {
    pub fn keys(&self) -> Keys {
        Keys::new(&Secret::new(self.identity.clone()), &self.recovery).unwrap()
    }
}

pub fn archive_with(fake: &FakeGitHub, secrets: &Secrets, max_attachment_bytes: u64) -> Archive {
    let config = ArchiveConfig {
        api: fake.url(),
        repository: REPOSITORY.to_owned(),
        token: Secret::new(TOKEN.to_owned()),
        keys: secrets.keys(),
        times: vec![time!(03:00)],
        time_zone: TimeZone::default(),
        max_attachment_bytes,
    };
    Archive::new(config, Duration::ZERO).unwrap()
}

pub struct Fixture {
    pub db: TestDb,
    pub store: Arc<Store>,
    pub now: Arc<AtomicI64>,
    pub clock: Clock,
    pub fake: FakeGitHub,
    pub storage: Storage,
    pub secrets: Secrets,
}

pub async fn setup() -> Option<Fixture> {
    let db = dedoduro_test_support::database().await?;
    migrate(db.connection()).await.unwrap();
    let now = Arc::new(AtomicI64::new(START.unix_timestamp()));
    let ticks = now.clone();
    let clock: Clock = Arc::new(move || {
        OffsetDateTime::from_unix_timestamp(ticks.load(Ordering::SeqCst)).unwrap()
    });
    let store = Arc::new(Store::new(
        db.connection().clone(),
        clock.clone(),
        StoreConfig::default(),
    ));
    Some(Fixture {
        db,
        store,
        now,
        clock,
        fake: FakeGitHub::start().await,
        storage: Storage::memory(),
        secrets: secrets(),
    })
}

pub fn ctx() -> CallContext {
    CallContext {
        author: Author {
            token: TOKEN_ID.parse::<TokenId>().unwrap(),
            label: TOKEN_LABEL.to_owned(),
            session: None,
            agent: None,
        },
        cwd: None,
        git_remote: None,
        project: ProjectArg::FromContext,
    }
}

pub async fn add(store: &Store, value: Value) -> (RecordId, VersionId) {
    let input: NewRecord = serde_json::from_value(value).unwrap();
    let written = store.add(&ctx(), input).await.unwrap();
    (written.id, written.version)
}

pub struct File {
    pub record: RecordId,
    pub version: VersionId,
}

impl Fixture {
    pub fn at(&self, moment: OffsetDateTime) {
        self.now.store(moment.unix_timestamp(), Ordering::SeqCst);
    }

    pub async fn note(&self, title: &str) -> (RecordId, VersionId) {
        add(
            &self.store,
            json!({"kind": "note", "project": "none", "title": title, "body": format!("body of {title}")}),
        )
        .await
    }

    pub async fn file(&self, name: &str, size: usize, in_bucket: bool) -> File {
        let request = UploadRequest::New {
            project: ProjectArg::None,
            path: None,
            name: name.to_owned(),
            mime: "application/octet-stream".to_owned(),
            attach_to: None,
        };
        let ticket = self
            .store
            .request_upload(&ctx(), request, u64::MAX)
            .await
            .unwrap();
        let claim = self
            .store
            .start_upload(ticket.id, ticket.token.expose())
            .await
            .unwrap();
        let written = self
            .store
            .finish_upload(
                claim,
                size as u64,
                lower_hex(Sha256::digest(contents(name, size))),
                u64::MAX,
                Vec::new(),
            )
            .await
            .unwrap();
        if in_bucket {
            let key = object_key(written.id, written.version);
            self.storage
                .put_bytes(&key, contents(name, size).into())
                .await
                .unwrap();
        }
        File {
            record: written.id,
            version: written.version,
        }
    }

    pub async fn sql(&self, statement: String) {
        self.db
            .connection()
            .execute_raw(Statement::from_string(DbBackend::Postgres, statement))
            .await
            .unwrap();
    }

    pub async fn delete(&self, record: RecordId) {
        self.sql(format!(
            "INSERT INTO tokens (id, label, hash, created_at) VALUES ('{TOKEN_ID}', '{TOKEN_LABEL}', '\\x00', now())"
        ))
        .await;
        let pending = self
            .store
            .request(&ctx(), Action::Delete { record })
            .await
            .unwrap();
        self.store
            .approve(pending.id, Approver::Container)
            .await
            .unwrap();
    }

    pub fn archive(&self) -> Archive {
        archive_with(&self.fake, &self.secrets, LIMIT)
    }

    pub async fn run_with(
        &self,
        archive: &Archive,
        storage: Option<&Storage>,
    ) -> Result<Pushed, RunError> {
        archive
            .run(self.db.connection(), storage, (self.clock)(), &self.clock)
            .await
    }

    pub async fn run(&self, archive: &Archive) -> Result<Pushed, RunError> {
        self.run_with(archive, Some(&self.storage)).await
    }

    pub async fn pushed(&self, archive: &Archive) -> Pushed {
        self.run(archive).await.unwrap()
    }

    pub async fn record_paths(&self, keys: &Keys) -> BTreeMap<String, Group> {
        archive::groups(self.db.connection())
            .await
            .unwrap()
            .into_iter()
            .map(|group| (keys.records_path(group), group))
            .collect()
    }
}

pub fn contents(name: &str, size: usize) -> Vec<u8> {
    name.bytes().cycle().take(size).collect()
}
