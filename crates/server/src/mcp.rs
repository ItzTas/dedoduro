mod descriptions;
mod errors;
pub(crate) mod params;

use crate::app::AppState;
use crate::auth::Principal;
use crate::confirm::{clock_time, confirm_url};
use crate::ops::{Attachment, Fetched, Kinds, Listing, Ops, Settled, caller};
use crate::storage::Storage;
use axum::http::request::Parts;
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::PendingId;
use dedoduro_core::model::{CallContext, ProjectArg};
use dedoduro_core::panel::{PanelLevel, render};
use dedoduro_core::pending::{Action, PendingState};
use dedoduro_core::store::{Store, Written};
use errors::Failure;
use params::{
    AddParams, DefineParams, EditParams, GetParams, Hook, IdParams, KindsParams, LinkParams,
    ListParams, MoveParams, RequestUploadParams, SearchParams, SetParams,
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
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;
use time::OffsetDateTime;
use url::Url;

const CONFIRM: &str = "confirm";
const ELICITATION_TIMEOUT: Duration = Duration::from_secs(120);
const OWNER_POLL: Duration = Duration::from_millis(250);

#[derive(Clone)]
pub struct Diary {
    ops: Ops,
    store: Arc<Store>,
    public_url: Url,
    storage: Option<Storage>,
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

fn context(
    extensions: &Extensions,
    hook: &Hook,
    project: ProjectArg,
) -> Result<CallContext, Failure> {
    let principal = extensions
        .get::<Parts>()
        .and_then(|parts| parts.extensions.get::<Principal>())
        .ok_or(Failure::Unauthenticated)?;
    Ok(caller(principal, hook, project))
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

impl Diary {
    pub fn new(state: &AppState) -> Self {
        Self {
            ops: state.ops.clone(),
            store: state.store.clone(),
            public_url: state.public_url.clone(),
            storage: state.storage.clone(),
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
        let deadline = (self.ops.clock)() + ELICITATION_TIMEOUT;
        match request
            .peer
            .create_elicitation_with_timeout(params, Some(ELICITATION_TIMEOUT))
            .await
        {
            Ok(result) if result.action == ElicitationAction::Accept => {
                self.wait_for_owner(pending.id, deadline).await?;
            }
            Ok(result) => self.react(pending.id, &result.action).await?,
            Err(error) => tracing::warn!(%error, "the confirmation dialog got no answer"),
        }
        Ok(complete(self.answer(pending.id).await?))
    }

    async fn wait_for_owner(&self, id: PendingId, deadline: OffsetDateTime) -> Result<(), Failure> {
        loop {
            let (_, state) = self.store.pending(id).await?;
            if state != PendingState::Waiting || (self.ops.clock)() >= deadline {
                return Ok(());
            }
            tokio::time::sleep(OWNER_POLL).await;
        }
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
        Ok(written(
            &self.ops.add(&ctx, params, self.storage.as_ref()).await?,
        ))
    }

    #[tool(description = descriptions::EDIT)]
    async fn edit(
        &self,
        Parameters(params): Parameters<EditParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, ProjectArg::FromContext)?;
        Ok(written(&self.ops.edit(&ctx, params).await?))
    }

    #[tool(description = descriptions::GET)]
    async fn get(
        &self,
        Parameters(params): Parameters<GetParams>,
        extensions: Extensions,
    ) -> Result<CallToolResponse, Failure> {
        let ctx = context(&extensions, &params.hook, ProjectArg::FromContext)?;
        match self.ops.get(&ctx, params).await? {
            Fetched::Record(record) => {
                let mut content = vec![ContentBlock::text(encode(&record)?)];
                let shown = self
                    .ops
                    .attachment(&record, self.storage.as_ref(), &self.public_url)
                    .await;
                match shown {
                    Some(Attachment::Image { data, mime }) => {
                        content.push(ContentBlock::image(data, mime));
                    }
                    Some(Attachment::Text(text)) => content.push(ContentBlock::text(text)),
                    None => {}
                }
                Ok(CallToolResult::success(content).into())
            }
            Fetched::Project { record, panel } => Ok(complete(format!(
                "{}\n\nid: {}\nversion: {}",
                render(&panel, PanelLevel::Full),
                record.id,
                record.version.id
            ))),
        }
    }

    #[tool(description = descriptions::HISTORY)]
    async fn history(
        &self,
        Parameters(params): Parameters<IdParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, ProjectArg::FromContext)?;
        encode(&self.ops.history(&ctx, params).await?)
    }

    #[tool(description = descriptions::LIST)]
    async fn list(
        &self,
        Parameters(params): Parameters<ListParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, params.project.clone())?;
        match self.ops.list(&ctx, params).await? {
            Listing::Page(page) => encode(&page),
            Listing::Report(markdown) => Ok(markdown),
        }
    }

    #[tool(description = descriptions::SEARCH)]
    async fn search(
        &self,
        Parameters(params): Parameters<SearchParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, ProjectArg::FromContext)?;
        encode(&self.ops.search(&ctx, params).await?)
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
        let record = self.ops.target(&params.id, &ctx).await?;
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
        let done = self.ops.link(&ctx, params).await?;
        let verb = if done.linked { "linked" } else { "unlinked" };
        Ok(format!("{verb}: {} {} {}", done.from, done.kind, done.to))
    }

    #[tool(description = descriptions::SET)]
    async fn set(
        &self,
        Parameters(params): Parameters<SetParams>,
        state: RequestState,
        answers: Answers,
        request: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, Failure> {
        let ctx = context(&request.extensions, &params.hook, ProjectArg::FromContext)?;
        match self.ops.set(&ctx, params).await? {
            Settled::Updated(id) => Ok(complete(format!("updated: {id}"))),
            Settled::Unfreeze(record) => {
                let action = Action::Unfreeze { record };
                self.confirmation(&ctx, action, state, answers, &request)
                    .await
            }
        }
    }

    #[tool(name = "move", description = descriptions::MOVE)]
    async fn move_folder(
        &self,
        Parameters(params): Parameters<MoveParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, params.project.clone())?;
        let moved = self.ops.move_folder(&ctx, params).await?;
        Ok(format!("moved: {moved} records"))
    }

    #[tool(description = descriptions::KINDS)]
    async fn kinds(
        &self,
        Parameters(params): Parameters<KindsParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, params.project.clone())?;
        match self.ops.kinds(&ctx, params).await? {
            Kinds::Detail(detail) => encode(&detail),
            Kinds::List(entries) => Ok(entries
                .into_iter()
                .map(|entry| {
                    let note = if entry.available {
                        ""
                    } else {
                        " (not available yet)"
                    };
                    format!("{}: {}{note}", entry.name, entry.summary)
                })
                .collect::<Vec<_>>()
                .join("\n")),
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
        let defined = self.ops.define(&ctx, params).await?;
        let mut text = "defined".to_string();
        if defined.kinds_changed {
            text.push_str("; the kind list changed");
            if let Err(error) = peer.notify_tool_list_changed().await {
                tracing::warn!(%error, "cannot send notifications/tools/list_changed");
            }
        }
        if !defined.redacted.is_empty() {
            text.push_str(&format!("\nredacted: {}", defined.redacted.join(", ")));
        }
        Ok(text)
    }

    #[tool(description = descriptions::REQUEST_UPLOAD)]
    async fn request_upload(
        &self,
        Parameters(params): Parameters<RequestUploadParams>,
        extensions: Extensions,
    ) -> Result<String, Failure> {
        let ctx = context(&extensions, &params.hook, params.project.clone())?;
        Ok(self
            .ops
            .request_upload(&ctx, params, self.storage.as_ref(), &self.public_url)
            .await?
            .text)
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
        let custom = self.ops.custom_kinds().await.map_err(|error| {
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
