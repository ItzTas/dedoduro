use super::{CallContext, CoreError, Store, ensure_project, sql, write};
use crate::entity::{record_current, records};
use crate::ids::RecordId;
use crate::model::{PathError, VersionPatch, normalize_path};
use sea_orm::{EntityTrait, FromQueryResult};
use uuid::Uuid;

impl Store {
    pub async fn move_folder(
        &self,
        ctx: &CallContext,
        project: Option<RecordId>,
        from: &str,
        to: &str,
    ) -> Result<u32, CoreError> {
        let from = normalize_path(from)?.ok_or(PathError::Root)?;
        let to = normalize_path(to)?.unwrap_or_default();
        let mut writer = self.writer(ctx).await?;
        if let Some(project) = project {
            ensure_project(&writer.txn, project).await?;
        }
        let inside = records::Model::find_by_statement(sql(
            "SELECT r.* FROM records r JOIN record_current c ON c.record_id = r.id
             WHERE c.project IS NOT DISTINCT FROM $1 AND starts_with(c.path, $2)
             ORDER BY r.id FOR UPDATE OF r",
            vec![project.map(Uuid::from).into(), from.clone().into()],
        ))
        .all(&writer.txn)
        .await?;
        let frozen: Vec<RecordId> = inside
            .iter()
            .filter(|record| record.frozen)
            .map(|record| record.id.into())
            .collect();
        if !frozen.is_empty() {
            return Err(CoreError::FrozenInFolder(frozen));
        }
        let mut moved = 0;
        for record in &inside {
            let current = record_current::Entity::find_by_id(record.id)
                .one(&writer.txn)
                .await?
                .ok_or(CoreError::NotFound(record.id.into()))?;
            let path = current.path.unwrap_or_default();
            let patch = VersionPatch {
                path: Some(Some(format!("{to}{}", &path[from.len()..]))),
                ..VersionPatch::default()
            };
            write::revise(&mut writer, record, patch).await?;
            moved += 1;
        }
        writer.commit().await?;
        Ok(moved)
    }
}
