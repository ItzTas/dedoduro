use super::{CallContext, CoreError, Store, sql};
use crate::entity::{record_versions, records};
use crate::ids::RecordId;
use crate::kinds::SessionData;
use crate::model::{NewRecord, ProjectArg, VersionPatch};
use sea_orm::{ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QueryOrder, SqlErr};
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

const OPEN: &str = "open";
const CLOSED: &str = "closed";

fn encode(data: &SessionData) -> Result<Value, CoreError> {
    serde_json::to_value(data).map_err(|error| DbErr::Json(error.to_string()).into())
}

fn decode(data: Value) -> Result<SessionData, CoreError> {
    serde_json::from_value(data).map_err(|error| DbErr::Json(error.to_string()).into())
}

impl Store {
    pub async fn session_record(&self, session: &str) -> Result<Option<RecordId>, CoreError> {
        let found = records::Entity::find()
            .filter(records::Column::ClaudeSession.eq(session))
            .one(&self.db)
            .await?;
        Ok(found.map(|record| record.id.into()))
    }

    pub async fn start_session(
        &self,
        ctx: &CallContext,
        session: &str,
        project: RecordId,
    ) -> Result<RecordId, CoreError> {
        if let Some(id) = self.session_record(session).await? {
            self.reopen_session(ctx, id).await?;
            return Ok(id);
        }
        let data = SessionData {
            cwd: ctx.cwd.clone(),
            started_at: (self.clock)(),
            ended_at: None,
        };
        let input = NewRecord {
            kind: "session".to_string(),
            project: ProjectArg::Id(project),
            path: None,
            name: None,
            title: None,
            status: Some(OPEN.to_string()),
            r#type: None,
            body: String::new(),
            data: encode(&data)?,
            tags: Vec::new(),
            refs: Vec::new(),
            links: Vec::new(),
            distinct: false,
        };
        match self.add_for_session(ctx, input, session).await {
            Ok(written) => Ok(written.id),
            Err(CoreError::Db(error))
                if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) =>
            {
                self.session_record(session)
                    .await?
                    .ok_or(CoreError::Db(error))
            }
            Err(error) => Err(error),
        }
    }

    async fn reopen_session(&self, ctx: &CallContext, id: RecordId) -> Result<(), CoreError> {
        let view = self.get(id).await?;
        if view.version.status.as_deref() != Some(CLOSED) {
            return Ok(());
        }
        let mut data = decode(view.version.data.clone())?;
        data.ended_at = None;
        let patch = VersionPatch {
            status: Some(OPEN.to_string()),
            data: Some(encode(&data)?),
            ..VersionPatch::default()
        };
        self.edit(ctx, id, view.version.id, patch).await?;
        Ok(())
    }

    pub async fn end_session(
        &self,
        ctx: &CallContext,
        session: &str,
    ) -> Result<Option<RecordId>, CoreError> {
        let Some(id) = self.session_record(session).await? else {
            return Ok(None);
        };
        let view = self.get(id).await?;
        if view.version.status.as_deref() == Some(CLOSED) {
            return Ok(Some(id));
        }
        let mut data = decode(view.version.data.clone())?;
        data.ended_at = Some((self.clock)());
        let patch = VersionPatch {
            status: Some(CLOSED.to_string()),
            data: Some(encode(&data)?),
            ..VersionPatch::default()
        };
        self.edit(ctx, id, view.version.id, patch).await?;
        Ok(Some(id))
    }

    pub async fn needs_handoff(&self, session: &str) -> Result<bool, CoreError> {
        let Some(id) = self.session_record(session).await? else {
            return Ok(false);
        };
        let versions = record_versions::Entity::find()
            .filter(record_versions::Column::RecordId.eq(Uuid::from(id)))
            .order_by_asc(record_versions::Column::CreatedAt)
            .order_by_asc(record_versions::Column::Id)
            .all(&self.db)
            .await?;
        let mut previous = "";
        let mut written: Option<OffsetDateTime> = None;
        for version in &versions {
            if version.body != previous {
                written = Some(version.created_at);
            }
            previous = &version.body;
        }
        let row = self
            .db
            .query_one_raw(sql(
                "SELECT count(*) FROM records r
                 WHERE r.author->>'session' = $1 AND r.id <> $2
                   AND ($3::timestamptz IS NULL OR r.created_at > $3)
                   AND NOT EXISTS (SELECT 1 FROM record_versions run WHERE run.id = r.current_version_id
                       AND r.kind = 'test_run' AND run.data->>'recorded_by' = 'hook')",
                vec![session.into(), Uuid::from(id).into(), written.into()],
            ))
            .await?;
        let created: i64 = row
            .ok_or_else(|| DbErr::RecordNotFound("handoff count".to_string()))?
            .try_get_by_index(0)?;
        Ok(created > 0)
    }
}
