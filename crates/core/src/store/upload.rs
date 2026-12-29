use super::write::{insert_record, revise_as};
use super::{
    CallContext, Store, Written, author_of, find_record, links, lock_record, resolve_project, sql,
    to_json,
};
use crate::entity::{record_versions, uploads};
use crate::error::CoreError;
use crate::files::{
    self, FinishedUpload, QuotaState, UPLOAD_VALID, UploadClaim, UploadRequest, UploadTicket,
};
use crate::ids::{RecordId, UploadId, VersionId};
use crate::kinds::FileData;
use crate::model::{NewRecord, ProjectArg, VersionPatch, normalize_path};
use crate::secret::Secret;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, ConnectionTrait, DbErr, EntityTrait};
use sea_orm::{DatabaseTransaction, TransactionTrait};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

const TOKEN_BYTES: usize = 32;

struct Target {
    record: RecordId,
    version: VersionId,
    existing: bool,
    project: Option<Uuid>,
    path: Option<String>,
    name: String,
    mime: String,
    attach_to: Option<RecordId>,
}

fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn new_token() -> Result<String, CoreError> {
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes)
        .map_err(|_| DbErr::Custom("the system cannot provide random bytes".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

async fn new_target(
    txn: &DatabaseTransaction,
    ctx: &CallContext,
    project: &ProjectArg,
    path: Option<&str>,
    name: String,
    mime: String,
    attach_to: Option<RecordId>,
) -> Result<Target, CoreError> {
    if name.trim().is_empty() {
        return Err(CoreError::InvalidArgument("name must not be empty".into()));
    }
    let project = resolve_project(txn, ctx, project).await?;
    let path = match path {
        Some(path) => normalize_path(path)?,
        None => None,
    };
    if let Some(target) = attach_to {
        find_record(txn, target).await?;
    }
    let taken = txn
        .query_one_raw(sql(
            "SELECT 1 FROM record_current WHERE project IS NOT DISTINCT FROM $1 AND path IS NOT DISTINCT FROM $2 AND name = $3",
            vec![project.into(), path.clone().into(), name.clone().into()],
        ))
        .await?;
    if taken.is_some() {
        return Err(CoreError::NameTaken {
            path: path.unwrap_or_else(|| "/".to_string()),
            name,
        });
    }
    Ok(Target {
        record: RecordId::new(),
        version: VersionId::new(),
        existing: false,
        project,
        path,
        name,
        mime,
        attach_to,
    })
}

async fn version_target(
    txn: &DatabaseTransaction,
    record: RecordId,
    mime: Option<String>,
) -> Result<Target, CoreError> {
    let found = find_record(txn, record).await?;
    if found.kind != "file" {
        return Err(CoreError::InvalidArgument(format!(
            "record {record} is not a file"
        )));
    }
    if found.frozen {
        return Err(CoreError::Frozen(record));
    }
    let current = found
        .current_version_id
        .ok_or(CoreError::NotFound(record))?;
    let version = record_versions::Entity::find_by_id(current)
        .one(txn)
        .await?
        .ok_or(CoreError::NotFound(record))?;
    let data: FileData =
        serde_json::from_value(version.data).map_err(|error| DbErr::Json(error.to_string()))?;
    Ok(Target {
        record,
        version: VersionId::new(),
        existing: true,
        project: found.project,
        path: version.path,
        name: version.name.unwrap_or_default(),
        mime: mime.unwrap_or(data.mime),
        attach_to: None,
    })
}

impl Store {
    pub async fn request_upload(
        &self,
        ctx: &CallContext,
        request: UploadRequest,
        quota: u64,
    ) -> Result<UploadTicket, CoreError> {
        let txn = self.db.begin().await?;
        let used = files::quota_used(&txn).await?;
        let state = QuotaState { used, quota };
        if used >= quota {
            return Err(CoreError::QuotaFull(state));
        }
        let target = match request {
            UploadRequest::New {
                project,
                path,
                name,
                mime,
                attach_to,
            } => new_target(&txn, ctx, &project, path.as_deref(), name, mime, attach_to).await?,
            UploadRequest::Version { record, mime } => version_target(&txn, record, mime).await?,
        };
        let now = (self.clock)();
        let token = new_token()?;
        let id = UploadId::new();
        uploads::ActiveModel {
            id: Set(id.into()),
            token_hash: Set(token_hash(&token)),
            record_id: Set(target.record.into()),
            version_id: Set(target.version.into()),
            existing: Set(target.existing),
            project: Set(target.project),
            path: Set(target.path),
            name: Set(target.name),
            mime: Set(target.mime),
            attach_to: Set(target.attach_to.map(Into::into)),
            author: Set(to_json(&ctx.author)?),
            created_at: Set(now),
            expires_at: Set(now + UPLOAD_VALID),
            started_at: Set(None),
            completed_at: Set(None),
        }
        .insert(&txn)
        .await?;
        txn.commit().await?;
        Ok(UploadTicket {
            id,
            token: Secret::new(token),
            expires_at: now + UPLOAD_VALID,
            quota: state,
        })
    }

    pub async fn finished_upload(&self, id: UploadId) -> Result<FinishedUpload, CoreError> {
        let row = self
            .db
            .query_one_raw(sql(
                "SELECT record_id, version_id, completed_at IS NOT NULL FROM uploads WHERE id = $1",
                vec![Uuid::from(id).into()],
            ))
            .await?
            .ok_or_else(|| CoreError::InvalidArgument(format!("no upload {id}")))?;
        if !row.try_get_by_index::<bool>(2)? {
            return Err(CoreError::UploadNotFinished(id));
        }
        let record: Uuid = row.try_get_by_index(0)?;
        let version: Uuid = row.try_get_by_index(1)?;
        Ok(FinishedUpload {
            record: record.into(),
            version: version.into(),
        })
    }

    pub async fn start_upload(&self, id: UploadId, token: &str) -> Result<UploadClaim, CoreError> {
        let row = self
            .db
            .query_one_raw(sql(
                "UPDATE uploads SET started_at = $3
                 WHERE id = $1 AND token_hash = $2 AND started_at IS NULL AND expires_at > $3
                 RETURNING record_id, version_id, existing, project, path, name, mime, attach_to, author",
                vec![
                    Uuid::from(id).into(),
                    token_hash(token).into(),
                    (self.clock)().into(),
                ],
            ))
            .await?
            .ok_or(CoreError::UploadRefused)?;
        let record: Uuid = row.try_get_by_index(0)?;
        let version: Uuid = row.try_get_by_index(1)?;
        let project: Option<Uuid> = row.try_get_by_index(3)?;
        let attach_to: Option<Uuid> = row.try_get_by_index(7)?;
        Ok(UploadClaim {
            id,
            record: record.into(),
            version: version.into(),
            existing: row.try_get_by_index(2)?,
            project: project.map(Into::into),
            path: row.try_get_by_index(4)?,
            name: row.try_get_by_index(5)?,
            mime: row.try_get_by_index(6)?,
            attach_to: attach_to.map(Into::into),
            author: row.try_get_by_index::<Value>(8)?,
        })
    }

    pub async fn finish_upload(
        &self,
        claim: UploadClaim,
        size: u64,
        sha256: String,
        quota: u64,
        redacted: Vec<&'static str>,
    ) -> Result<Written, CoreError> {
        let author = author_of(claim.author.clone())?;
        let ctx = CallContext {
            author,
            cwd: None,
            git_remote: None,
            project: ProjectArg::None,
        };
        let txn = self.db.begin().await?;
        let mut writer = self.writer_in(txn, &ctx.author).await?;
        let used = files::quota_used(&writer.txn).await?;
        if used.saturating_add(size) > quota {
            return Err(CoreError::QuotaFull(QuotaState { used, quota }));
        }
        let data = serde_json::to_value(FileData {
            key: claim.key(),
            mime: claim.mime.clone(),
            size,
            sha256,
        })
        .map_err(|error| DbErr::Json(error.to_string()))?;
        if claim.existing {
            let record = lock_record(&writer.txn, claim.record).await?;
            if record.frozen {
                return Err(CoreError::Frozen(claim.record));
            }
            let patch = VersionPatch {
                data: Some(data),
                ..VersionPatch::default()
            };
            revise_as(&mut writer, &record, patch, claim.version).await?;
        } else {
            let input = NewRecord {
                kind: "file".to_string(),
                project: claim.project.map_or(ProjectArg::None, ProjectArg::Id),
                path: claim.path.clone(),
                name: Some(claim.name.clone()),
                title: None,
                status: None,
                r#type: None,
                body: String::new(),
                data,
                tags: Vec::new(),
                refs: Vec::new(),
                links: Vec::new(),
                distinct: false,
            };
            let ids = Some((claim.record, claim.version));
            insert_record(&mut writer, &ctx, input, None, ids).await?;
            if let Some(target) = claim.attach_to {
                links::insert_link(&mut writer, claim.record, target, "attached_to").await?;
            }
        }
        writer
            .txn
            .execute_raw(sql(
                "UPDATE uploads SET completed_at = $2 WHERE id = $1",
                vec![Uuid::from(claim.id).into(), writer.now.into()],
            ))
            .await?;
        let mut hits = writer.commit().await?;
        for hit in redacted {
            if !hits.contains(&hit) {
                hits.push(hit);
            }
        }
        Ok(Written {
            id: claim.record,
            version: claim.version,
            redacted: hits,
            next: None,
        })
    }
}
