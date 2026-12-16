use crate::auth::Principal;
use crate::mcp::params::{
    AddParams, DefineParams, EditParams, GetParams, Hook, IdParams, KindsParams, LinkParams,
    ListParams, MoveParams, SearchParams, SetParams, View, What,
};
use dedoduro_core::clock::Clock;
use dedoduro_core::entity::{kinds as kind_rows, link_kinds, records, statuses, type_rules};
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::RecordId;
use dedoduro_core::kinds::{self, KindDef};
use dedoduro_core::model::{Author, CallContext, ProjectArg, Reference, Tag, VersionPatch};
use dedoduro_core::panel::Panel;
use dedoduro_core::report::{ReportFilter, render_markdown};
use dedoduro_core::resolve::resolve_arg;
use dedoduro_core::search::{Hit, SearchQuery};
use dedoduro_core::store::{
    Defined, Definition, HistoryEntry, LinkChange, ListPage, ListQuery, RecordView, SetChange,
    Store, Written,
};
use sea_orm::prelude::Uuid;
use sea_orm::{ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;
use time::OffsetDateTime;

pub const NO_SESSION_RECORD: &str = "this session has no record: the folder is in no project";

#[derive(Debug)]
pub enum Fault {
    Core(CoreError),
    NoSessionRecord,
}

impl From<CoreError> for Fault {
    fn from(error: CoreError) -> Self {
        Self::Core(error)
    }
}

impl From<sea_orm::DbErr> for Fault {
    fn from(error: sea_orm::DbErr) -> Self {
        Self::Core(error.into())
    }
}

pub enum Fetched {
    Record(Box<RecordView>),
    Project {
        record: Box<RecordView>,
        panel: Box<Panel>,
    },
}

pub enum Listing {
    Page(ListPage),
    Report(String),
}

#[derive(Debug, Serialize)]
pub struct Linked {
    pub linked: bool,
    pub from: RecordId,
    pub to: RecordId,
    pub kind: String,
}

pub enum Settled {
    Updated(RecordId),
    Unfreeze(RecordId),
}

#[derive(Debug, Serialize)]
pub struct KindEntry {
    pub name: String,
    pub summary: String,
    pub builtin: bool,
    pub available: bool,
}

pub enum Kinds {
    List(Vec<KindEntry>),
    Detail(Value),
}

pub fn caller(principal: &Principal, hook: &Hook, project: ProjectArg) -> CallContext {
    let present = |text: &Option<String>| text.clone().filter(|text| !text.is_empty());
    CallContext {
        author: Author {
            token: principal.token,
            label: principal.label.clone(),
            session: present(&hook.session),
            agent: present(&hook.agent),
        },
        cwd: present(&hook.cwd),
        git_remote: present(&hook.git_remote),
        project,
    }
}

fn needed<T>(value: Option<T>, what: &str) -> Result<T, CoreError> {
    value.ok_or_else(|| CoreError::InvalidArgument(format!("define {what}")))
}

#[derive(Clone)]
pub struct Ops {
    pub(crate) store: Arc<Store>,
    pub(crate) database: DatabaseConnection,
    pub(crate) clock: Clock,
}

impl Ops {
    pub fn new(store: Arc<Store>, database: DatabaseConnection, clock: Clock) -> Self {
        Self {
            store,
            database,
            clock,
        }
    }

    pub async fn target(&self, id: &str, ctx: &CallContext) -> Result<RecordId, Fault> {
        if id != "current" {
            return id.parse().map_err(|_| {
                CoreError::InvalidArgument(format!("id {id} is neither a record id nor current"))
                    .into()
            });
        }
        let session = ctx.author.session.as_deref().ok_or_else(|| {
            CoreError::InvalidArgument(
                "id current needs the session the dedoduro plugin fills in".to_string(),
            )
        })?;
        let record = records::Entity::find()
            .filter(records::Column::ClaudeSession.eq(session))
            .one(&self.database)
            .await?;
        record
            .map(|record| record.id.into())
            .ok_or(Fault::NoSessionRecord)
    }

    pub async fn add(&self, ctx: &CallContext, params: AddParams) -> Result<Written, Fault> {
        Ok(self.store.add(ctx, params.record()).await?)
    }

    pub async fn edit(&self, ctx: &CallContext, params: EditParams) -> Result<Written, Fault> {
        let id = self.target(&params.id, ctx).await?;
        let patch = VersionPatch {
            path: params.path,
            name: params.name,
            title: params.title,
            status: params.status,
            r#type: params.type_name,
            body: params.body,
            data: params.data,
        };
        Ok(self.store.edit(ctx, id, params.base_version, patch).await?)
    }

    pub async fn get(&self, ctx: &CallContext, params: GetParams) -> Result<Fetched, Fault> {
        let id = self.target(&params.id, ctx).await?;
        if let Some(version) = params.version {
            return Ok(Fetched::Record(Box::new(
                self.store.get_version(id, version).await?,
            )));
        }
        let record = Box::new(self.store.get(id).await?);
        if record.kind != "project" {
            return Ok(Fetched::Record(record));
        }
        let panel = Box::new(self.store.panel(id, ctx.author.session.as_deref()).await?);
        Ok(Fetched::Project { record, panel })
    }

    pub async fn history(
        &self,
        ctx: &CallContext,
        params: IdParams,
    ) -> Result<Vec<HistoryEntry>, Fault> {
        let id = self.target(&params.id, ctx).await?;
        Ok(self.store.history(id).await?)
    }

    pub async fn list(&self, ctx: &CallContext, params: ListParams) -> Result<Listing, Fault> {
        if params.view == Some(View::Report) {
            return self.list_report(ctx, params).await.map(Listing::Report);
        }
        let defaults = ListQuery::default();
        let query = ListQuery {
            project: params.project,
            kind: params.kind,
            path: params.path,
            status: params.status,
            tags: params.tags,
            since: params.since,
            until: params.until,
            limit: params.limit.unwrap_or(defaults.limit),
            cursor: params.cursor,
        };
        Ok(Listing::Page(self.store.list(ctx, query).await?))
    }

    async fn list_report(&self, ctx: &CallContext, params: ListParams) -> Result<String, Fault> {
        let refused = [
            ("kind", params.kind.is_some()),
            ("path", params.path.is_some()),
            ("status", params.status.is_some()),
            ("limit", params.limit.is_some()),
            ("cursor", params.cursor.is_some()),
        ]
        .into_iter()
        .filter(|(_, given)| *given)
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
        if !refused.is_empty() {
            return Err(CoreError::InvalidArgument(format!(
                "a report does not take {}",
                refused.join(", ")
            ))
            .into());
        }
        self.report(ctx, params.since, params.until, params.tags, None)
            .await
    }

    pub async fn report(
        &self,
        ctx: &CallContext,
        since: Option<OffsetDateTime>,
        until: Option<OffsetDateTime>,
        tags: Vec<Tag>,
        reference: Option<Reference>,
    ) -> Result<String, Fault> {
        let project = resolve_arg(&self.database, ctx, &ctx.project)
            .await?
            .ok_or_else(|| CoreError::InvalidArgument("a report needs a project".to_string()))?;
        let since =
            since.ok_or_else(|| CoreError::InvalidArgument("a report needs since".to_string()))?;
        let mut tags = tags.into_iter();
        let tag = tags.next();
        if tags.next().is_some() {
            return Err(
                CoreError::InvalidArgument("a report takes at most one tag".to_string()).into(),
            );
        }
        let filter = ReportFilter { tag, reference };
        let until = until.unwrap_or_else(|| (self.clock)());
        let report = self
            .store
            .report(project, since, until, Some(filter))
            .await?;
        Ok(render_markdown(&report))
    }

    pub async fn search(&self, ctx: &CallContext, params: SearchParams) -> Result<Vec<Hit>, Fault> {
        let defaults = SearchQuery::default();
        let query = SearchQuery {
            query: params.query,
            project: params.project,
            kind: params.kind,
            tags: params.tags,
            since: params.since,
            until: params.until,
            status: params.status,
            history: params.history,
            limit: params.limit.unwrap_or(defaults.limit),
        };
        Ok(self.store.search(ctx, query).await?)
    }

    pub async fn link(&self, ctx: &CallContext, params: LinkParams) -> Result<Linked, Fault> {
        let (from, to, kind) = (params.from, params.to, params.kind);
        let change = if params.remove {
            LinkChange::Remove {
                from,
                to,
                kind: kind.clone(),
            }
        } else {
            LinkChange::Add {
                from,
                to,
                kind: kind.clone(),
            }
        };
        self.store.link(ctx, change).await?;
        Ok(Linked {
            linked: !params.remove,
            from,
            to,
            kind,
        })
    }

    pub async fn set(&self, ctx: &CallContext, mut params: SetParams) -> Result<Settled, Fault> {
        let id = self.target(&params.id, ctx).await?;
        let mut changes = Vec::new();
        if let Some(pinned) = params.pinned {
            changes.push(SetChange::Pin(pinned));
        }
        if params.frozen == Some(true) {
            changes.push(SetChange::Freeze);
        }
        if let Some((add, remove)) = params.tag_change() {
            changes.push(SetChange::Tags { add, remove });
        }
        if let Some((add, remove)) = params.ref_change() {
            changes.push(SetChange::Refs { add, remove });
        }
        if let Some(project) = params.project {
            changes.push(SetChange::Project(project));
        }
        if params.frozen == Some(false) && !changes.is_empty() {
            return Err(CoreError::InvalidArgument(
                "frozen: false needs the owner's confirmation, so send it without other changes"
                    .to_string(),
            )
            .into());
        }
        if params.frozen == Some(false) {
            return Ok(Settled::Unfreeze(id));
        }
        if changes.is_empty() {
            return Err(CoreError::InvalidArgument(
                "set needs pinned, frozen, tags, refs or project".to_string(),
            )
            .into());
        }
        self.store.set(ctx, id, changes).await?;
        Ok(Settled::Updated(id))
    }

    pub async fn move_folder(&self, ctx: &CallContext, params: MoveParams) -> Result<u32, Fault> {
        let project = resolve_arg(&self.database, ctx, &params.project).await?;
        Ok(self
            .store
            .move_folder(ctx, project, &params.from, &params.to)
            .await?)
    }

    pub async fn kinds(&self, ctx: &CallContext, params: KindsParams) -> Result<Kinds, Fault> {
        match params.name.as_deref() {
            Some(name) => self.kind_detail(name, ctx).await.map(Kinds::Detail),
            None => self.kind_list().await.map(Kinds::List),
        }
    }

    pub async fn custom_kinds(&self) -> Result<Vec<(String, String)>, CoreError> {
        let rows = kind_rows::Entity::find()
            .filter(kind_rows::Column::Builtin.eq(false))
            .order_by_asc(kind_rows::Column::Name)
            .all(&self.database)
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.name, row.summary))
            .collect())
    }

    async fn kind_list(&self) -> Result<Vec<KindEntry>, Fault> {
        let rows = kind_rows::Entity::find()
            .order_by_asc(kind_rows::Column::Name)
            .all(&self.database)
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

    async fn kind_detail(&self, name: &str, ctx: &CallContext) -> Result<Value, Fault> {
        let row = kind_rows::Entity::find_by_id(name)
            .one(&self.database)
            .await?
            .ok_or_else(|| CoreError::UnknownKind(name.to_string()))?;
        let (project, note) = match resolve_arg(&self.database, ctx, &ctx.project).await {
            Ok(project) => (project.map(Uuid::from), None),
            Err(CoreError::NoProject { .. }) => (None, None),
            Err(CoreError::AmbiguousProject { candidates }) => {
                let names = candidates
                    .into_iter()
                    .map(|(_, name)| name)
                    .collect::<Vec<_>>()
                    .join(", ");
                let note = format!(
                    "this folder matches several projects ({names}), so these are the global statuses; pass project for a project's own"
                );
                (None, Some(note))
            }
            Err(error) => return Err(error.into()),
        };
        let scope = Condition::any()
            .add(statuses::Column::Project.is_null())
            .add(statuses::Column::Project.eq(project));
        let statuses = statuses::Entity::find()
            .filter(statuses::Column::Kind.eq(name))
            .filter(scope)
            .order_by_asc(statuses::Column::Project.is_not_null())
            .order_by_asc(statuses::Column::Position)
            .all(&self.database)
            .await?;
        let touches = |kinds: &Option<Vec<String>>| {
            kinds
                .as_ref()
                .is_none_or(|kinds| kinds.iter().any(|kind| kind == name))
        };
        let links = link_kinds::Entity::find()
            .order_by_asc(link_kinds::Column::Name)
            .all(&self.database)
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
            .all(&self.database)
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

    pub async fn define(&self, ctx: &CallContext, params: DefineParams) -> Result<Defined, Fault> {
        let definition = self.definition(ctx, params).await?;
        Ok(self.store.define(ctx, definition).await?)
    }

    async fn definition(
        &self,
        ctx: &CallContext,
        params: DefineParams,
    ) -> Result<Definition, Fault> {
        let project = match &params.project {
            Some(arg) => resolve_arg(&self.database, ctx, arg).await?,
            None => None,
        };
        Ok(match params.what {
            What::Kind => Definition::Kind {
                name: needed(params.name, "kind needs name")?,
                summary: needed(params.summary, "kind needs summary")?,
                schema: needed(params.schema, "kind needs schema")?,
            },
            What::Status => Definition::Status {
                kind: needed(params.kind, "status needs kind")?,
                project,
                name: needed(params.name, "status needs name")?,
                category: needed(params.category, "status needs category")?,
            },
            What::LinkKind => Definition::LinkKind {
                name: needed(params.name, "link_kind needs name")?,
                from_kinds: params.from_kinds,
                to_kinds: params.to_kinds,
            },
            What::TypeRule => Definition::TypeRule {
                project,
                pattern: needed(params.pattern, "type_rule needs pattern")?,
                r#type: needed(params.type_name, "type_rule needs type")?,
            },
            What::SecretException => Definition::SecretException {
                rule: needed(params.rule, "secret_exception needs rule")?,
                value: needed(params.value, "secret_exception needs value")?,
            },
        })
    }
}
