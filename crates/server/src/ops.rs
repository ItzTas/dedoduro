use crate::auth::Principal;
use crate::confirm::clock_time;
use crate::mcp::params::{
    AddParams, DefineParams, EditParams, GetParams, Hook, IdParams, KindsParams, LinkParams,
    ListParams, MoveParams, RequestUploadParams, SearchParams, SetParams, View, What,
};
use crate::storage::Storage;
use dedoduro_core::clock::Clock;
use dedoduro_core::entity::records;
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::RecordId;
use dedoduro_core::model::{Author, CallContext, ProjectArg, Reference, Tag, VersionPatch};
use dedoduro_core::panel::Panel;
use dedoduro_core::report::{ReportFilter, render_markdown};
use dedoduro_core::resolve::resolve_arg;
use dedoduro_core::search::{Hit, SearchQuery};
use dedoduro_core::store::{
    Defined, Definition, HistoryEntry, KindEntry, LinkChange, ListPage, ListQuery, RecordView,
    SetChange, Store, Written,
};
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use serde::Serialize;
use serde_json::Value;
use std::sync::Arc;
use time::OffsetDateTime;
use url::Url;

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

fn human_bytes(bytes: u64) -> String {
    const UNITS: [(&str, f64); 3] = [("GB", 1e9), ("MB", 1e6), ("KB", 1e3)];
    let size = bytes as f64;
    UNITS.iter().find(|(_, scale)| size >= *scale).map_or_else(
        || format!("{bytes} B"),
        |(unit, scale)| format!("{:.1} {unit}", size / scale),
    )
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
        Ok(match params.name.as_deref() {
            Some(name) => Kinds::Detail(self.store.kind_detail(ctx, name).await?),
            None => Kinds::List(self.store.kind_list().await?),
        })
    }

    pub async fn request_upload(
        &self,
        ctx: &CallContext,
        params: RequestUploadParams,
        storage: Option<&Storage>,
        public_url: &Url,
    ) -> Result<String, Fault> {
        let storage = storage.ok_or(CoreError::StorageOff)?;
        let ticket = self
            .store
            .request_upload(ctx, params.request()?, storage.quota())
            .await?;
        let mut text = format!(
            "upload with: curl -T <file> '{}/upload/{}?token={}' (expires {} UTC, works once)",
            public_url.as_str().trim_end_matches('/'),
            ticket.id,
            ticket.token.expose(),
            clock_time(ticket.expires_at),
        );
        if ticket.quota.warn() {
            text.push_str(&format!(
                "\nstorage: {} of {} used ({}%)",
                human_bytes(ticket.quota.used),
                human_bytes(ticket.quota.quota),
                ticket.quota.percent()
            ));
        }
        Ok(text)
    }

    pub async fn custom_kinds(&self) -> Result<Vec<(String, String)>, CoreError> {
        self.store.custom_kinds().await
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
