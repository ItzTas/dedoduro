pub mod export;
pub mod github;
pub mod markdown;
mod report;
mod run;
mod schedule;
pub mod seal;

pub use report::{status, warning};
pub use schedule::spawn;

use crate::config::ArchiveConfig;
use crate::storage::{Storage, StorageError};
use dedoduro_core::archive::{self, Leftovers, Month};
use dedoduro_core::clock::Clock;
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::VersionId;
use dedoduro_core::schedule::TimeZone;
use github::{GitHub, GitHubError};
use sea_orm::{DatabaseConnection, DbErr, TransactionTrait};
use seal::{Keys, MAX_PLAIN_BYTES, SealError};
use std::error::Error;
use std::iter;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use time::{OffsetDateTime, Time};
use tokio::task::JoinError;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pushed {
    pub files: usize,
    pub removed: usize,
    pub commits: usize,
    pub skipped: usize,
    pub unknown: usize,
    pub wait: Option<Duration>,
}

#[derive(Debug, Error)]
pub enum RunError {
    #[error("another archive run is going on")]
    Busy,
    #[error(transparent)]
    GitHub(#[from] GitHubError),
    #[error("cannot read or save the diary for the archive")]
    Database(#[from] CoreError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Seal(#[from] SealError),
    #[error("cannot write a month of the diary as text")]
    Render(#[from] serde_json::Error),
    #[error("the preparation of an archive file stopped")]
    Task(#[from] JoinError),
    #[error("the records of {month} are too large to encrypt")]
    TooLarge { month: Month },
    #[error("attachment {version} is too large to encrypt")]
    AttachmentTooLarge { version: VersionId },
    #[error("GitHub refused the file of the records of {month} ({status})")]
    MonthRefused { month: Month, status: u16 },
    #[error("GitHub refused the file of attachment {version} ({status})")]
    AttachmentRefused { version: VersionId, status: u16 },
}

pub struct Archive {
    github: GitHub,
    keys: Arc<Keys>,
    times: Vec<Time>,
    time_zone: TimeZone,
    max_attachment_bytes: u64,
    seal_limit: u64,
}

impl Archive {
    pub fn new(config: ArchiveConfig, pause: Duration) -> anyhow::Result<Archive> {
        let github = GitHub::new(config.api, config.repository, config.token, pause)?;
        Ok(Archive {
            github,
            keys: Arc::new(config.keys),
            times: config.times,
            time_zone: config.time_zone,
            max_attachment_bytes: config.max_attachment_bytes,
            seal_limit: MAX_PLAIN_BYTES,
        })
    }

    pub fn with_seal_limit(self, seal_limit: u64) -> Self {
        Self { seal_limit, ..self }
    }

    pub async fn run(
        &self,
        db: &DatabaseConnection,
        storage: Option<&Storage>,
        due: OffsetDateTime,
        clock: &Clock,
    ) -> Result<Pushed, RunError> {
        let lock = db.begin().await.map_err(database)?;
        if !archive::try_lock(&lock).await? {
            return Err(RunError::Busy);
        }
        let result = run::push(self, db, storage, due, clock).await;
        if let Err(error) = lock.rollback().await {
            tracing::warn!(error = %causes(&error, None), "cannot release the archive lock");
        }
        result
    }

    pub async fn run_to_end(
        &self,
        db: &DatabaseConnection,
        storage: Option<&Storage>,
        clock: &Clock,
        mut wait: impl AsyncFnMut(Duration),
    ) -> Result<Pushed, RunError> {
        let due = clock();
        let mut total = Pushed::default();
        loop {
            let result = self.run(db, storage, due, clock).await;
            if let Err(error) = self.record(db, &result, clock()).await {
                tracing::warn!(error = %causes(&error, None), "cannot record the archive run");
            }
            let pause = match result {
                Ok(pushed) => {
                    total.files += pushed.files;
                    total.removed += pushed.removed;
                    total.commits += pushed.commits;
                    total.skipped = pushed.skipped;
                    total.unknown = pushed.unknown;
                    let Some(pause) = pushed.wait else {
                        return Ok(total);
                    };
                    pause
                }
                Err(RunError::GitHub(GitHubError::RateLimited { wait })) => wait,
                Err(error) => return Err(error),
            };
            wait(pause).await;
        }
    }

    pub async fn record(
        &self,
        db: &DatabaseConnection,
        result: &Result<Pushed, RunError>,
        now: OffsetDateTime,
    ) -> Result<(), CoreError> {
        match result {
            Ok(Pushed {
                wait: None,
                skipped,
                unknown,
                ..
            }) => {
                let leftovers = Leftovers {
                    skipped_attachments: *skipped as u64,
                    unknown_files: *unknown as u64,
                };
                archive::succeeded(db, leftovers, now).await
            }
            Ok(_) | Err(RunError::Busy) => Ok(()),
            Err(error) => archive::failed(db, &error.to_string(), now).await,
        }
    }

    pub fn next_time(&self, after: OffsetDateTime) -> Result<OffsetDateTime, CoreError> {
        self.time_zone.next_of(&self.times, after)
    }
}

fn causes(error: &(dyn Error + 'static), storage: Option<&Storage>) -> String {
    let text = iter::successors(Some(error), |&error| error.source())
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(": ");
    match storage {
        Some(storage) => storage.without_keys(text),
        None => text,
    }
}

fn database(error: DbErr) -> RunError {
    RunError::Database(error.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::github::GitHubError;
    use crate::config::StorageConfig;
    use axum::Router;
    use axum::http::StatusCode;
    use dedoduro_core::secret::Secret;
    use tokio::net::TcpListener;

    const ACCESS_KEY: &str = "diary-access-key";
    const SECRET_KEY: &str = "diary-secret-key";

    async fn storage_that_echoes_its_keys() -> Storage {
        let body = format!("<Error><Key>{ACCESS_KEY}</Key><Secret>{SECRET_KEY}</Secret></Error>");
        let app = Router::new().fallback(move || async move { (StatusCode::FORBIDDEN, body) });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        Storage::s3(&StorageConfig {
            endpoint: format!("http://{address}").parse().unwrap(),
            bucket: "diary".to_owned(),
            region: "us-east-1".to_owned(),
            access_key_id: Secret::new(ACCESS_KEY.to_owned()),
            secret_access_key: Secret::new(SECRET_KEY.to_owned()),
            quota_bytes: u64::MAX,
        })
        .unwrap()
    }

    #[tokio::test]
    async fn a_logged_error_carries_its_causes() {
        let unreachable = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get("http://127.0.0.1:1")
            .send()
            .await
            .unwrap_err();
        let error = RunError::GitHub(GitHubError::from(unreachable));

        let logged = causes(&error, None);

        assert!(logged.starts_with("cannot talk to GitHub: "), "{logged}");
        assert!(logged.contains("Connection refused"), "{logged}");
    }

    #[tokio::test]
    async fn a_logged_storage_error_does_not_carry_the_keys() {
        let storage = storage_that_echoes_its_keys().await;
        let error = RunError::Storage(storage.reachable().await.unwrap_err());

        let logged = causes(&error, Some(&storage));

        assert!(logged.contains("403"), "{logged}");
        assert!(logged.contains("[REDACTED]"), "{logged}");
        assert!(!logged.contains(ACCESS_KEY), "{logged}");
        assert!(!logged.contains(SECRET_KEY), "{logged}");
    }
}
