use super::{CallContext, CoreError, Store};
use crate::entity::{kinds as kind_rows, link_kinds, statuses, type_rules};
use crate::kinds::{self, KindDef};
use crate::model::ProjectArg;
use crate::resolve::resolve_arg;
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KindEntry {
    pub name: String,
    pub summary: String,
    pub builtin: bool,
    pub available: bool,
}

impl Store {
    pub async fn kind_list(&self) -> Result<Vec<KindEntry>, CoreError> {
        let rows = kind_rows::Entity::find()
            .order_by_asc(kind_rows::Column::Name)
            .all(&self.db)
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| KindEntry {
                available: !(row.builtin && kinds::UNAVAILABLE.contains(&row.name.as_str())),
                name: row.name,
                summary: row.summary,
                builtin: row.builtin,
            })
            .collect())
    }

    pub async fn custom_kinds(&self) -> Result<Vec<(String, String)>, CoreError> {
        let rows = kind_rows::Entity::find()
            .filter(kind_rows::Column::Builtin.eq(false))
            .order_by_asc(kind_rows::Column::Name)
            .all(&self.db)
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.name, row.summary))
            .collect())
    }

    pub async fn kind_detail(&self, ctx: &CallContext, name: &str) -> Result<Value, CoreError> {
        let row = kind_rows::Entity::find_by_id(name)
            .one(&self.db)
            .await?
            .ok_or_else(|| CoreError::UnknownKind(name.to_string()))?;
        let (project, note) = self.statuses_scope(ctx).await?;
        let scope = Condition::any()
            .add(statuses::Column::Project.is_null())
            .add(statuses::Column::Project.eq(project));
        let statuses = statuses::Entity::find()
            .filter(statuses::Column::Kind.eq(name))
            .filter(scope)
            .order_by_asc(statuses::Column::Project.is_not_null())
            .order_by_asc(statuses::Column::Position)
            .all(&self.db)
            .await?;
        let touches = |kinds: &Option<Vec<String>>| {
            kinds
                .as_ref()
                .is_none_or(|kinds| kinds.iter().any(|kind| kind == name))
        };
        let links = link_kinds::Entity::find()
            .order_by_asc(link_kinds::Column::Name)
            .all(&self.db)
            .await?
            .into_iter()
            .filter(|link| touches(&link.from_kinds) || touches(&link.to_kinds));
        let rules = type_rules::Entity::find()
            .filter(
                Condition::any()
                    .add(type_rules::Column::Project.is_null())
                    .add(type_rules::Column::Project.eq(project)),
            )
            .order_by_asc(type_rules::Column::Id)
            .all(&self.db)
            .await?;
        let kind = KindDef {
            name: row.name,
            builtin: row.builtin,
            summary: row.summary,
            schema: row.schema,
        };
        let mut detail = json!({
            "name": kind.name,
            "summary": kind.summary,
            "fields": kinds::fields(&kind),
            "statuses": statuses.into_iter().map(|status| json!({
                "name": status.name,
                "category": status.category,
                "project": status.project,
            })).collect::<Vec<_>>(),
            "link_kinds": links.map(|link| json!({
                "name": link.name,
                "from": link.from_kinds,
                "to": link.to_kinds,
            })).collect::<Vec<_>>(),
            "type_rules": rules.into_iter().map(|rule| json!({
                "pattern": rule.pattern,
                "type": rule.type_name,
                "project": rule.project,
            })).collect::<Vec<_>>(),
        });
        if let Some(note) = note {
            detail["note"] = Value::String(note);
        }
        Ok(detail)
    }

    async fn statuses_scope(
        &self,
        ctx: &CallContext,
    ) -> Result<(Option<Uuid>, Option<String>), CoreError> {
        let arg: &ProjectArg = &ctx.project;
        match resolve_arg(&self.db, ctx, arg).await {
            Ok(project) => Ok((project.map(Uuid::from), None)),
            Err(CoreError::NoProject { .. }) => Ok((None, None)),
            Err(CoreError::AmbiguousProject { candidates }) => {
                let names = candidates
                    .into_iter()
                    .map(|(_, name)| name)
                    .collect::<Vec<_>>()
                    .join(", ");
                let note = format!(
                    "this folder matches several projects ({names}), so these are the global statuses; pass project for a project's own"
                );
                Ok((None, Some(note)))
            }
            Err(error) => Err(error),
        }
    }
}
