mod descriptions;
mod errors;
mod params;

use crate::app::AppState;
use crate::auth::Principal;
use crate::confirm::{clock_time, confirm_url};
use axum::http::request::Parts;
use dedoduro_core::clock::Clock;
use dedoduro_core::entity::{kinds as kind_rows, link_kinds, records, statuses, type_rules};
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::{PendingId, RecordId};
use dedoduro_core::kinds::{self, KindDef};
use dedoduro_core::model::{Author, CallContext, ProjectArg, VersionPatch};
use dedoduro_core::panel::{PanelLevel, render};
use dedoduro_core::pending::{Action, PendingState};
use dedoduro_core::report::{ReportFilter, render_markdown};
use dedoduro_core::resolve::resolve_arg;
use dedoduro_core::search::SearchQuery;
use dedoduro_core::store::{Definition, LinkChange, ListQuery, SetChange, Store, Written};
use errors::Failure;
use params::{
    AddParams, DefineParams, EditParams, GetParams, Hook, HookParams, IdParams, KindsParams,
    LinkParams, ListParams, MoveParams, SearchParams, SetParams, View, What,
};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::{InputResponses as Answers, RequestState};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CacheScope, CallToolResponse, CallToolResult, ContentBlock, ElicitRequest, ElicitRequestParams,
    ElicitResult, ElicitationAction, Extensions, Implementation, InputRequest, InputRequests,
    InputRequiredResult, InputResponses, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
    ResultType, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, Peer, RoleServer, ServerHandler, tool, tool_handler, tool_router};
use sea_orm::prelude::Uuid;
use sea_orm::{ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};
use serde::Serialize;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

const CONFIRM: &str = "confirm";
const ELICITATION_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone)]
pub struct Diary {
    store: Arc<Store>,
    database: DatabaseConnection,
    clock: Clock,
    public_url: Url,
    tool_router: ToolRouter<Self>,
}

fn complete(text: String) -> CallToolResponse {
    CallToolResult::success(vec![ContentBlock::text(text)]).into()
}

fn url_elicitation(request: &RequestContext<RoleServer>) -> bool {
    request
        .client_capabilities()
        .and_then(|capabilities| capabilities.elicitation)
        .is_some_and(|elicitation| elicitation.url.is_some())
}

fn stateless(request: &RequestContext<RoleServer>) -> bool {
    request
        .protocol_version()
        .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
}

fn present(text: &Option<String>) -> Option<String> {
    text.clone().filter(|text| !text.is_empty())
}

fn context(
    extensions: &Extensions,
    hook: &Hook,
    project: ProjectArg,
) -> Result<CallContext, Failure> {
    let principal = extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<Principal>())
        .ok_or(Failure::Unauthenticated)?;
    Ok(CallContext {
        author: Author {
            token: principal.token,
            label: principal.label.clone(),
            session: present(&hook.session),
            agent: present(&hook.agent),
        },
        cwd: present(&hook.cwd),
        git_remote: present(&hook.git_remote),
        project,
    })
}

fn written(written: &Written) -> String {
    let mut text = format!("id: {}\nversion: {}", written.id, written.version);
    if !written.redacted.is_empty() {
        text.push_str(&format!("\nredacted: {}", written.redacted.join(", ")));
    }
    text
}

fn encode<T: Serialize>(value: &T) -> Result<String, Failure> {
    serde_json::to_string(value).map_err(Failure::Encode)
}

fn needed<T>(value: Option<T>, what: &str) -> Result<T, Failure> {
    value.ok_or_else(|| CoreError::InvalidArgument(format!("define {what}")).into())
}

async fn optional_project(
    db: &DatabaseConnection,
    ctx: &CallContext,
    arg: &ProjectArg,
) -> Result<Option<RecordId>, CoreError> {
    match resolve_arg(db, ctx, arg).await {
        Err(CoreError::NoProject { .. }) => Ok(None),
        resolved => resolved,
    }
}

impl Diary {
    pub fn new(state: &AppState) -> Self {
        Self {
            store: state.store.clone(),
            database: state.database.clone(),
            clock: state.clock.clone(),
            public_url: state.public_url.clone(),
            tool_router: Self::tool_router(),
        }
    }

    async fn confirmation(
        &self,
        ctx: &CallContext,
        action: Action,
        RequestState(state): RequestState,
        Answers(answers): Answers,
        request: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, Failure> {
        if let Some(state) = state {
            return Ok(complete(self.resume(ctx, &action, &state, answers).await?));
        }
        let pending = self.store.request(ctx, action).await?;
        if !url_elicitation(request) {
            return Ok(complete(self.answer(pending.id).await?));
        }
        let params = ElicitRequestParams::UrlElicitationParams {
            meta: None,
            message: pending.summary.clone(),
            url: confirm_url(&self.public_url, pending.id),
            elicitation_id: pending.id.to_string(),
        };
        if stateless(request) {
            let mut requests = InputRequests::new();
            requests.insert(
                CONFIRM.to_string(),
                InputRequest::Elicitation(ElicitRequest::new(params)),
            );
            return Ok(
                InputRequiredResult::new(Some(requests), Some(pending.id.to_string())).into(),
            );
        }
        match request
            .peer
            .create_elicitation_with_timeout(params, Some(ELICITATION_TIMEOUT))
            .await
        {
            Ok(result) => self.react(pending.id, &result.action).await?,
            Err(error) => tracing::warn!(%error, "the confirmation dialog got no answer"),
        }
        Ok(complete(self.answer(pending.id).await?))
    }

    async fn react(&self, id: PendingId, action: &ElicitationAction) -> Result<(), Failure> {
        if !matches!(action, ElicitationAction::Decline) {
            return Ok(());
        }
        match self.store.decline(id).await {
            Ok(()) | Err(CoreError::PendingDecided(_) | CoreError::PendingExpired(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn resume(
        &self,
        ctx: &CallContext,
        action: &Action,
        state: &str,
        answers: Option<InputResponses>,
    ) -> Result<String, Failure> {
        let mismatch = || {
            Failure::from(CoreError::InvalidArgument(
                "request_state does not name a pending action this token asked for".to_string(),
            ))
        };
        let id: PendingId = state.parse().map_err(|_| mismatch())?;
        let pending = match self.store.pending(id).await {
            Ok((pending, _)) => pending,
            Err(CoreError::PendingNotFound(_)) => return Err(mismatch()),
            Err(error) => return Err(error.into()),
        };
        if pending.requested_by != Some(ctx.author.token) || pending.action != *action {
            return Err(mismatch());
        }
        let answer = answers
            .and_then(|mut answers| answers.remove(CONFIRM))
            .and_then(|answer| serde_json::from_value::<ElicitResult>(answer).ok());
        if let Some(answer) = answer {
            self.react(id, &answer.action).await?;
        }
        self.answer(id).await
    }

    async fn answer(&self, id: PendingId) -> Result<String, Failure> {
        let (pending, state) = self.store.pending(id).await?;
        Ok(match state {
            PendingState::Waiting => format!(
                "pending: confirm at {} (expires {} UTC)\nnot run yet: {}",
                confirm_url(&self.public_url, id),
                clock_time(pending.expires_at),
                pending.summary
            ),
            PendingState::Done(outcome) => format!("done: {}", outcome.summary),
            PendingState::Declined => format!(
                "declined: nothing ran; the owner declined to confirm: {}",
                pending.summary
            ),
            PendingState::Changed => format!(
                "changed: nothing ran; the target changed after the request: {}. Request it again",
                pending.summary
            ),
            PendingState::Expired => format!(
                "expired: nothing ran; nobody confirmed in time: {}. Ask again if it still matters",
                pending.summary
            ),
        })
    }

    async fn target(&self, id: &str, ctx: &CallContext) -> Result<RecordId, Failure> {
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
            .await
            .map_err(CoreError::from)?;
        record
            .map(|record| record.id.into())
            .ok_or(Failure::NoSessionRecord)
    }

    async fn custom_kinds(&self) -> Result<Vec<(String, String)>, CoreError> {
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

    async fn kind_list(&self) -> Result<String, Failure> {
        let rows = kind_rows::Entity::find()
            .order_by_asc(kind_rows::Column::Name)
            .all(&self.database)
            .await
            .map_err(CoreError::from)?;
        Ok(rows
            .into_iter()
            .map(|row| {
                if row.builtin && kinds::UNAVAILABLE.contains(&row.name.as_str()) {
                    format!("{}: {} (not available yet)", row.name, row.summary)
                } else {
                    format!("{}: {}", row.name, row.summary)
                }
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }

    async fn kind_detail(&self, name: &str, ctx: &CallContext) -> Result<String, Failure> {
        let row = kind_rows::Entity::find_by_id(name)
            .one(&self.database)
            .await
            .map_err(CoreError::from)?
            .ok_or_else(|| CoreError::UnknownKind(name.to_string()))?;
        let project = optional_project(&self.database, ctx, &ctx.project)
            .await?
            .map(Uuid::from);
        let scope = Condition::any()
            .add(statuses::Column::Project.is_null())
            .add(statuses::Column::Project.eq(project));
        let statuses = statuses::Entity::find()
            .filter(statuses::Column::Kind.eq(name))
            .filter(scope)
            .order_by_asc(statuses::Column::Project.is_not_null())
            .order_by_asc(statuses::Column::Position)
            .all(&self.database)
            .await
            .map_err(CoreError::from)?;
        let touches = |kinds: &Option<Vec<String>>| {
            kinds
                .as_ref()
                .is_none_or(|kinds| kinds.iter().any(|kind| kind == name))
        };
        let links = link_kinds::Entity::find()
            .order_by_asc(link_kinds::Column::Name)
            .all(&self.database)
            .await
            .map_err(CoreError::from)?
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
            .await
            .map_err(CoreError::from)?;
        let kind = KindDef {
            name: row.name,
            builtin: row.builtin,
            summary: row.summary,
            schema: row.schema,
        };
        encode(&json!({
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
        }))
    }

    async fn report(&self, params: ListParams, ctx: &CallContext) -> Result<String, Failure> {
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
        let project = resolve_arg(&self.database, ctx, &ctx.project)
            .await?
            .ok_or_else(|| CoreError::InvalidArgument("a report needs a project".to_string()))?;
        let since = params
            .since
            .ok_or_else(|| CoreError::InvalidArgument("a report needs since".to_string()))?;
        let until = params.until.unwrap_or_else(|| (self.clock)());
        let mut tags = params.tags.into_iter();
        let tag = tags.next();
        if tags.next().is_some() {
            return Err(
                CoreError::InvalidArgument("a report takes at most one tag".to_string()).into(),
            );
        }
        let filter = ReportFilter {
            tag,
            reference: None,
        };
        let report = self
            .store
            .report(project, since, until, Some(filter))
            .await?;
        Ok(render_markdown(&report))
    }

    async fn define_from(
        &self,
        params: DefineParams,
        ctx: &CallContext,
    ) -> Result<Definition, Failure> {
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

#[tool_router]
impl Diary {
    #[tool(description = descriptions::add(&[]))]
    async fn add(
        &self,
        Parameters(params): Parameters<AddParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, params.project.clone())?;
        let done = self.store.add(&ctx, params.record()).await?;
        Ok(written(&done))
    }

    #[tool(description = descriptions::EDIT)]
    async fn edit(
        &self,
        Parameters(params): Parameters<EditParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, ProjectArg::FromContext)?;
        let id = self.target(&params.id, &ctx).await?;
        let patch = VersionPatch {
            path: params.path,
            name: params.name,
            title: params.title,
            status: params.status,
            r#type: params.type_name,
            body: params.body,
            data: params.data,
        };
        let done = self
            .store
            .edit(&ctx, id, params.base_version, patch)
            .await?;
        Ok(written(&done))
    }

    #[tool(description = descriptions::GET)]
    async fn get(
        &self,
        Parameters(params): Parameters<GetParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, ProjectArg::FromContext)?;
        let id = self.target(&params.id, &ctx).await?;
        if let Some(version) = params.version {
            return encode(&self.store.get_version(id, version).await?);
        }
        let view = self.store.get(id).await?;
        if view.kind != "project" {
            return encode(&view);
        }
        let panel = self.store.panel(id, ctx.author.session.as_deref()).await?;
        Ok(format!(
            "{}\n\nid: {id}\nversion: {}",
            render(&panel, PanelLevel::Full),
            view.version.id
        ))
    }

    #[tool(description = descriptions::HISTORY)]
    async fn history(
        &self,
        Parameters(params): Parameters<IdParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, ProjectArg::FromContext)?;
        let id = self.target(&params.id, &ctx).await?;
        encode(&self.store.history(id).await?)
    }

    #[tool(description = descriptions::LIST)]
    async fn list(
        &self,
        Parameters(params): Parameters<ListParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, params.project.clone())?;
        if params.view == Some(View::Report) {
            return self.report(params, &ctx).await;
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
        encode(&self.store.list(&ctx, query).await?)
    }

    #[tool(description = descriptions::SEARCH)]
    async fn search(
        &self,
        Parameters(params): Parameters<SearchParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, params.project.clone())?;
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
        encode(&self.store.search(&ctx, query).await?)
    }

    #[tool(description = descriptions::DELETE)]
    async fn delete(
        &self,
        Parameters(params): Parameters<IdParams>,
        state: RequestState,
        answers: Answers,
        request: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, Failure> {
        let ctx = context(&request.extensions, &params.hook, ProjectArg::FromContext)?;
        let record = self.target(&params.id, &ctx).await?;
        self.confirmation(&ctx, Action::Delete { record }, state, answers, &request)
            .await
    }

    #[tool(description = descriptions::LINK)]
    async fn link(
        &self,
        Parameters(params): Parameters<LinkParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, ProjectArg::FromContext)?;
        let (from, to, kind) = (params.from, params.to, params.kind);
        let answer = format!("{from} {kind} {to}");
        if params.remove {
            self.store
                .link(&ctx, LinkChange::Remove { from, to, kind })
                .await?;
            return Ok(format!("unlinked: {answer}"));
        }
        self.store
            .link(&ctx, LinkChange::Add { from, to, kind })
            .await?;
        Ok(format!("linked: {answer}"))
    }

    #[tool(description = descriptions::SET)]
    async fn set(
        &self,
        Parameters(mut params): Parameters<SetParams>,
        state: RequestState,
        answers: Answers,
        request: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, Failure> {
        let ctx = context(&request.extensions, &params.hook, ProjectArg::FromContext)?;
        let id = self.target(&params.id, &ctx).await?;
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
            let action = Action::Unfreeze { record: id };
            return self
                .confirmation(&ctx, action, state, answers, &request)
                .await;
        }
        if changes.is_empty() {
            return Err(CoreError::InvalidArgument(
                "set needs pinned, frozen, tags, refs or project".to_string(),
            )
            .into());
        }
        self.store.set(&ctx, id, changes).await?;
        Ok(complete(format!("updated: {id}")))
    }

    #[tool(name = "move", description = descriptions::MOVE)]
    async fn move_folder(
        &self,
        Parameters(params): Parameters<MoveParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, params.project.clone())?;
        let project = resolve_arg(&self.database, &ctx, &params.project).await?;
        let moved = self
            .store
            .move_folder(&ctx, project, &params.from, &params.to)
            .await?;
        Ok(format!("moved: {moved} records"))
    }

    #[tool(description = descriptions::KINDS)]
    async fn kinds(
        &self,
        Parameters(params): Parameters<KindsParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, params.project.clone())?;
        match params.name.as_deref() {
            Some(name) => self.kind_detail(name, &ctx).await,
            None => self.kind_list().await,
        }
    }

    #[tool(description = descriptions::DEFINE)]
    async fn define(
        &self,
        Parameters(params): Parameters<DefineParams>,
        extensions: Extensions,
        peer: Peer<RoleServer>,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, ProjectArg::FromContext)?;
        let definition = self.define_from(params, &ctx).await?;
        if !self.store.define(&ctx, definition).await? {
            return Ok("defined".to_string());
        }
        if let Err(error) = peer.notify_tool_list_changed().await {
            tracing::warn!(%error, "cannot send notifications/tools/list_changed");
        }
        Ok("defined; the kind list changed".to_string())
    }

    #[tool(description = descriptions::REQUEST_UPLOAD)]
    async fn request_upload(
        &self,
        Parameters(params): Parameters<HookParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        context(&extensions, &params.hook, ProjectArg::FromContext)?;
        Err(CoreError::NotAvailableYet("request_upload".to_string()).into())
    }
}

#[tool_handler]
impl ServerHandler for Diary {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .build(),
        )
        .with_server_info(Implementation::new("dedoduro", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let custom = self.custom_kinds().await.map_err(|error| {
            tracing::error!(%error, "cannot read the kinds for the tool list");
            ErrorData::internal_error("internal error", None)
        })?;
        let mut tools = self.tool_router.list_all();
        for tool in &mut tools {
            tool.input_schema = params::compact(&tool.name, &tool.input_schema);
        }
        for tool in tools.iter_mut().filter(|tool| tool.name == "add") {
            tool.description = Some(descriptions::add(&custom).into());
        }
        let cacheable = context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28);
        Ok(ListToolsResult {
            result_type: Some(ResultType::COMPLETE),
            tools,
            meta: None,
            next_cursor: None,
            ttl_ms: cacheable.then_some(0),
            cache_scope: cacheable.then_some(CacheScope::Private),
        })
    }
}
