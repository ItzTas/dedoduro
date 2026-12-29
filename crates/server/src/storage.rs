use crate::config::StorageConfig;
use axum::body::Bytes;
use dedoduro_core::clock::Clock;
use dedoduro_core::error::CoreError;
use dedoduro_core::files::{self, UPLOAD_STALE};
use dedoduro_core::secret::Secret;
use futures_util::{Stream, StreamExt, TryStreamExt};
use object_store::aws::AmazonS3Builder;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{GetResult, ObjectStore, ObjectStoreExt, WriteMultipart};
use sea_orm::{DatabaseConnection, TransactionTrait};
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

const PART_CONCURRENCY: usize = 4;
const SWEEP_EVERY: Duration = Duration::from_secs(5 * 60);
const EXPIRE_EVERY: Duration = Duration::from_secs(60 * 60);
const SWEEP_BATCH: u32 = 100;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("the body is larger than the limit")]
    TooLarge,
    #[error("cannot read the body")]
    Body(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("the object storage failed")]
    Backend(#[from] object_store::Error),
}

#[derive(Clone)]
pub struct Storage {
    store: Arc<dyn ObjectStore>,
    quota: u64,
    credentials: Arc<[Secret]>,
}

impl Storage {
    pub fn s3(config: &StorageConfig) -> Result<Self, StorageError> {
        let store = AmazonS3Builder::new()
            .with_endpoint(config.endpoint.as_str().trim_end_matches('/'))
            .with_bucket_name(&config.bucket)
            .with_region(&config.region)
            .with_access_key_id(config.access_key_id.expose())
            .with_secret_access_key(config.secret_access_key.expose())
            .with_virtual_hosted_style_request(false)
            .with_allow_http(config.endpoint.scheme() == "http")
            .build()?;
        Ok(Self {
            store: Arc::new(store),
            quota: config.quota_bytes,
            credentials: [&config.access_key_id, &config.secret_access_key]
                .map(|secret| Secret::new(secret.expose().to_owned()))
                .into(),
        })
    }

    pub fn memory() -> Self {
        Self::over(Arc::new(InMemory::new()))
    }

    pub fn over(store: Arc<dyn ObjectStore>) -> Self {
        Self {
            store,
            quota: u64::MAX,
            credentials: Arc::new([]),
        }
    }

    pub fn with_quota(self, quota: u64) -> Self {
        Self { quota, ..self }
    }

    pub fn quota(&self) -> u64 {
        self.quota
    }

    pub fn without_keys(&self, text: String) -> String {
        self.credentials
            .iter()
            .fold(text, |text, key| text.replace(key.expose(), "[REDACTED]"))
    }

    pub async fn keys(&self) -> Result<Vec<String>, StorageError> {
        let mut found: Vec<String> = self
            .store
            .list(None)
            .map(|meta| meta.map(|meta| meta.location.to_string()))
            .try_collect()
            .await?;
        found.sort();
        Ok(found)
    }

    pub async fn put_stream<S, E>(
        &self,
        key: &str,
        stream: S,
        limit: u64,
    ) -> Result<u64, StorageError>
    where
        S: Stream<Item = Result<Bytes, E>>,
        E: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let upload = self.store.put_multipart(&Path::from(key)).await?;
        let mut writer = WriteMultipart::new(upload);
        let total = match feed(&mut writer, stream, limit).await {
            Ok(total) => total,
            Err(error) => {
                if let Err(abort) = writer.abort().await {
                    tracing::warn!(%abort, key, "cannot abort a multipart upload");
                }
                return Err(error);
            }
        };
        writer.finish().await?;
        Ok(total)
    }

    pub async fn put_bytes(&self, key: &str, bytes: Bytes) -> Result<(), StorageError> {
        self.store.put(&Path::from(key), bytes.into()).await?;
        Ok(())
    }

    pub async fn get(&self, key: &str) -> Result<GetResult, StorageError> {
        Ok(self.store.get(&Path::from(key)).await?)
    }

    pub async fn reachable(&self) -> Result<(), StorageError> {
        self.store.list(None).try_next().await?;
        Ok(())
    }

    pub async fn delete_prefix(&self, prefix: &str) -> Result<(), StorageError> {
        let prefix = Path::from(prefix);
        let listed = self
            .store
            .list(Some(&prefix))
            .map(|found| found.map(|meta| meta.location));
        let locations = futures_util::stream::once(std::future::ready(Ok(prefix.clone())))
            .chain(listed)
            .boxed();
        let mut deleted = self.store.delete_stream(locations);
        while let Some(result) = deleted.next().await {
            result?;
        }
        Ok(())
    }
}

pub fn spawn_background(
    database: DatabaseConnection,
    storage: Storage,
    clock: Clock,
    stop: CancellationToken,
) {
    let sweeping = stop.clone();
    let swept = database.clone();
    tokio::spawn(async move {
        every(SWEEP_EVERY, sweeping, || async {
            if let Err(error) = sweep_once(&swept, &storage).await {
                tracing::error!(%error, "cannot sweep the queued deletions");
            }
        })
        .await;
    });
    tokio::spawn(async move {
        every(EXPIRE_EVERY, stop, || async {
            if let Err(error) = expire_once(&database, &clock).await {
                tracing::error!(%error, "cannot expire the stale uploads");
            }
        })
        .await;
    });
}

async fn every<F, Fut>(period: Duration, stop: CancellationToken, mut pass: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut ticks = tokio::time::interval(period);
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            _ = ticks.tick() => pass().await,
        }
    }
}

pub async fn sweep_once(database: &DatabaseConnection, storage: &Storage) -> Result<(), CoreError> {
    for key in files::due_deletions(database, SWEEP_BATCH).await? {
        match storage.delete_prefix(&key).await {
            Ok(()) => files::deleted(database, &key).await?,
            Err(error) => {
                tracing::warn!(%error, "cannot delete a queued object");
                files::deletion_failed(database, &key, &error.to_string()).await?;
            }
        }
    }
    Ok(())
}

pub async fn expire_once(database: &DatabaseConnection, clock: &Clock) -> Result<(), CoreError> {
    let txn = database.begin().await?;
    let keys = files::expire_uploads(&txn, clock() - UPLOAD_STALE).await?;
    files::queue_deletion(&txn, &keys).await?;
    txn.commit().await?;
    Ok(())
}

async fn feed<S, E>(writer: &mut WriteMultipart, stream: S, limit: u64) -> Result<u64, StorageError>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let mut stream = pin!(stream);
    let mut total = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| StorageError::Body(error.into()))?;
        total += chunk.len() as u64;
        if total > limit {
            return Err(StorageError::TooLarge);
        }
        writer.put(chunk);
        writer.wait_for_capacity(PART_CONCURRENCY).await?;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;
    use std::convert::Infallible;

    async fn keys(storage: &Storage) -> Vec<String> {
        storage
            .store
            .list(None)
            .map(|meta| meta.unwrap().location.to_string())
            .collect()
            .await
    }

    fn chunks(sizes: &[usize]) -> impl Stream<Item = Result<Bytes, Infallible>> {
        stream::iter(
            sizes
                .iter()
                .map(|size| Ok(Bytes::from(vec![7u8; *size])))
                .collect::<Vec<_>>(),
        )
    }

    #[tokio::test]
    async fn put_stream_over_limit_leaves_nothing() {
        let storage = Storage::memory();

        let refused = storage
            .put_stream("r/v", chunks(&[4, 4, 3]), 10)
            .await
            .unwrap_err();

        assert!(matches!(refused, StorageError::TooLarge));
        assert!(keys(&storage).await.is_empty());
    }

    #[tokio::test]
    async fn put_stream_within_limit_stores_every_byte() {
        let storage = Storage::memory();

        let total = storage
            .put_stream("r/v", chunks(&[4, 4, 2]), 10)
            .await
            .unwrap();

        let stored = storage.get("r/v").await.unwrap().bytes().await.unwrap();
        assert_eq!(total, 10);
        assert_eq!(stored.len(), 10);
    }

    #[tokio::test]
    async fn put_stream_read_error_leaves_nothing() {
        let storage = Storage::memory();
        let broken = stream::iter(vec![
            Ok(Bytes::from_static(b"abc")),
            Err(std::io::Error::other("connection reset")),
        ]);

        let refused = storage.put_stream("r/v", broken, 10).await.unwrap_err();

        assert!(matches!(refused, StorageError::Body(_)));
        assert!(keys(&storage).await.is_empty());
    }

    #[tokio::test]
    async fn delete_prefix_removes_every_version() {
        let storage = Storage::memory();
        storage
            .put_bytes("r1/v1", Bytes::from_static(b"a"))
            .await
            .unwrap();
        storage
            .put_bytes("r1/v2", Bytes::from_static(b"b"))
            .await
            .unwrap();
        storage
            .put_bytes("r10/v1", Bytes::from_static(b"c"))
            .await
            .unwrap();

        storage.delete_prefix("r1").await.unwrap();

        assert_eq!(keys(&storage).await, ["r10/v1"]);
    }

    #[tokio::test]
    async fn delete_prefix_removes_an_exact_key() {
        let storage = Storage::memory();
        storage
            .put_bytes("r1/v1", Bytes::from_static(b"a"))
            .await
            .unwrap();
        storage
            .put_bytes("r1/v2", Bytes::from_static(b"b"))
            .await
            .unwrap();

        storage.delete_prefix("r1/v1").await.unwrap();

        assert_eq!(keys(&storage).await, ["r1/v2"]);
    }

    #[tokio::test]
    async fn get_of_a_missing_key_is_a_backend_error() {
        let storage = Storage::memory();

        let refused = storage.get("nope/nope").await.err().unwrap();

        assert!(matches!(
            refused,
            StorageError::Backend(object_store::Error::NotFound { .. })
        ));
    }
}
