use crate::error::CoreError;
use crate::ids::{RecordId, UploadId, VersionId};
use crate::model::ProjectArg;
use crate::secret::Secret;
use crate::store::sql;
use sea_orm::{ConnectionTrait, DbErr};
use serde::Serialize;
use serde_json::Value;
use time::{Duration, OffsetDateTime};

pub const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
pub const UPLOAD_VALID: Duration = Duration::minutes(15);
pub const UPLOAD_STALE: Duration = Duration::hours(24);

const TEXT_MIMES: [&str; 3] = [
    "application/json",
    "application/xml",
    "application/x-ndjson",
];
const TEXT_EXTENSIONS: [&str; 6] = [".txt", ".md", ".log", ".json", ".csv", ".xml"];

pub fn is_text(mime: &str, name: &str) -> bool {
    let mime = mime.split(';').next().unwrap_or_default().trim();
    let mime = mime.to_ascii_lowercase();
    let name = name.to_ascii_lowercase();
    mime.starts_with("text/")
        || TEXT_MIMES.contains(&mime.as_str())
        || TEXT_EXTENSIONS
            .iter()
            .any(|extension| name.ends_with(extension))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct QuotaState {
    pub used: u64,
    pub quota: u64,
}

impl QuotaState {
    pub fn warn(&self) -> bool {
        u128::from(self.used) * 100 >= u128::from(self.quota) * 80
    }

    pub fn percent(&self) -> u64 {
        let percent = u128::from(self.used) * 100 / u128::from(self.quota.max(1));
        u64::try_from(percent).unwrap_or(u64::MAX)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum UploadRequest {
    New {
        project: ProjectArg,
        path: Option<String>,
        name: String,
        mime: String,
        attach_to: Option<RecordId>,
    },
    Version {
        record: RecordId,
        mime: Option<String>,
    },
}

#[derive(Debug)]
pub struct UploadTicket {
    pub id: UploadId,
    pub token: Secret,
    pub expires_at: OffsetDateTime,
    pub quota: QuotaState,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UploadClaim {
    pub id: UploadId,
    pub record: RecordId,
    pub version: VersionId,
    pub existing: bool,
    pub project: Option<RecordId>,
    pub path: Option<String>,
    pub name: String,
    pub mime: String,
    pub attach_to: Option<RecordId>,
    pub author: Value,
}

impl UploadClaim {
    pub fn key(&self) -> String {
        object_key(self.record, self.version)
    }
}

pub fn lower_hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn object_key(record: RecordId, version: VersionId) -> String {
    format!("{record}/{version}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FinishedUpload {
    pub record: RecordId,
    pub version: VersionId,
}

impl FinishedUpload {
    pub fn key(&self) -> String {
        object_key(self.record, self.version)
    }
}

pub fn record_prefix(record: RecordId) -> String {
    format!("{record}/")
}

pub async fn quota_used(db: &impl ConnectionTrait) -> Result<u64, CoreError> {
    let row = db
        .query_one_raw(sql(
            "SELECT COALESCE(sum((v.data ->> 'size')::bigint), 0)::bigint FROM record_versions v JOIN records r ON r.id = v.record_id WHERE r.kind = 'file'",
            vec![],
        ))
        .await?
        .ok_or_else(|| DbErr::Custom("the quota query returned no row".into()))?;
    let used: i64 = row.try_get_by_index(0)?;
    Ok(u64::try_from(used).unwrap_or(0))
}

pub async fn queue_deletion(db: &impl ConnectionTrait, keys: &[String]) -> Result<(), CoreError> {
    if keys.is_empty() {
        return Ok(());
    }
    db.execute_raw(sql(
        "INSERT INTO blob_deletions (key) SELECT unnest($1::text[]) ON CONFLICT (key) DO NOTHING",
        vec![keys.to_vec().into()],
    ))
    .await?;
    Ok(())
}

pub async fn due_deletions(
    db: &impl ConnectionTrait,
    limit: u32,
) -> Result<Vec<String>, CoreError> {
    let rows = db
        .query_all_raw(sql(
            "SELECT key FROM blob_deletions ORDER BY attempts, queued_at, key LIMIT $1",
            vec![i64::from(limit).into()],
        ))
        .await?;
    let mut keys = Vec::with_capacity(rows.len());
    for row in rows {
        keys.push(row.try_get_by_index(0)?);
    }
    Ok(keys)
}

pub async fn deleted(db: &impl ConnectionTrait, key: &str) -> Result<(), CoreError> {
    db.execute_raw(sql(
        "DELETE FROM blob_deletions WHERE key = $1",
        vec![key.into()],
    ))
    .await?;
    Ok(())
}

pub async fn deletion_failed(
    db: &impl ConnectionTrait,
    key: &str,
    error: &str,
) -> Result<(), CoreError> {
    db.execute_raw(sql(
        "UPDATE blob_deletions SET attempts = attempts + 1, last_error = $2 WHERE key = $1",
        vec![key.into(), error.into()],
    ))
    .await?;
    Ok(())
}

pub async fn expire_uploads(
    db: &impl ConnectionTrait,
    created_before: OffsetDateTime,
) -> Result<Vec<String>, CoreError> {
    let rows = db
        .query_all_raw(sql(
            "DELETE FROM uploads WHERE created_at < $1 AND completed_at IS NULL RETURNING record_id::text || '/' || version_id::text",
            vec![created_before.into()],
        ))
        .await?;
    let mut keys = Vec::with_capacity(rows.len());
    for row in rows {
        keys.push(row.try_get_by_index(0)?);
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_decided_by_mime_or_extension() {
        assert!(is_text("text/markdown", "x"));
        assert!(is_text("Application/JSON; charset=utf-8", "x"));
        assert!(is_text("application/x-ndjson", "x"));
        assert!(is_text("application/octet-stream", "Build.LOG"));
        assert!(!is_text("image/png", "shot.png"));
        assert!(!is_text("application/octet-stream", "archive.tar.gz"));
    }

    #[test]
    fn quota_warns_from_eighty_percent() {
        let state = |used| QuotaState { used, quota: 100 };

        assert!(!state(79).warn());
        assert!(state(80).warn());
        assert_eq!(state(87).percent(), 87);
    }
}
