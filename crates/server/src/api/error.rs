use crate::INTERNAL;
use crate::ops::{Fault, NO_SESSION_RECORD};
use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use dedoduro_core::error::CoreError;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    detail: Value,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, message: String, detail: Value) -> Self {
        Self {
            status,
            code,
            message,
            detail,
        }
    }

    pub fn invalid_argument(message: String) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_argument",
            message,
            json!({}),
        )
    }

    pub fn internal(error: &dyn std::fmt::Display, doing: &str) -> Self {
        tracing::error!(%error, "{doing}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            INTERNAL.to_string(),
            json!({}),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = json!({
            "error": self.code,
            "message": self.message,
            "detail": self.detail,
        });
        (self.status, Json(body)).into_response()
    }
}

impl From<Fault> for ApiError {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Core(error) => error.into(),
            Fault::NoSessionRecord => Self::new(
                StatusCode::NOT_FOUND,
                "not_found",
                NO_SESSION_RECORD.to_string(),
                json!({}),
            ),
        }
    }
}

impl From<CoreError> for ApiError {
    fn from(error: CoreError) -> Self {
        let message = error.to_string();
        let (status, code, detail) = match error {
            CoreError::NotFound(id) => (StatusCode::NOT_FOUND, "not_found", json!({"id": id})),
            CoreError::PendingNotFound(id) => {
                (StatusCode::NOT_FOUND, "not_found", json!({"pending": id}))
            }
            CoreError::UnknownProject { name, known } => (
                StatusCode::NOT_FOUND,
                "unknown_project",
                json!({"name": name, "known": known}),
            ),
            CoreError::StaleVersion { current } => (
                StatusCode::CONFLICT,
                "stale_version",
                json!({"current": current}),
            ),
            CoreError::AmbiguousProject { candidates } => (
                StatusCode::CONFLICT,
                "ambiguous_project",
                json!({"candidates": candidates
                    .into_iter()
                    .map(|(id, name)| json!({"id": id, "name": name}))
                    .collect::<Vec<_>>()}),
            ),
            CoreError::DuplicateError { matches } => (
                StatusCode::CONFLICT,
                "duplicate_error",
                json!({"matches": matches}),
            ),
            CoreError::NameTaken { path, name } => (
                StatusCode::CONFLICT,
                "name_taken",
                json!({"path": path, "name": name}),
            ),
            CoreError::PendingDecided(id) => (
                StatusCode::CONFLICT,
                "pending_decided",
                json!({"pending": id}),
            ),
            CoreError::PendingChanged(id) => (
                StatusCode::CONFLICT,
                "pending_changed",
                json!({"pending": id}),
            ),
            CoreError::PendingExpired(id) => {
                (StatusCode::GONE, "pending_expired", json!({"pending": id}))
            }
            CoreError::InvalidData(invalid) => {
                let invalid = invalid.redacted();
                return Self::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_data",
                    invalid.to_string(),
                    json!({"kind": invalid.kind, "fields": invalid.fields, "errors": invalid.errors}),
                );
            }
            CoreError::InvalidPath(_) => {
                (StatusCode::UNPROCESSABLE_ENTITY, "invalid_path", json!({}))
            }
            CoreError::NoProject { cwd } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "no_project",
                json!({"cwd": cwd}),
            ),
            CoreError::UnknownKind(kind) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_kind",
                json!({"kind": kind}),
            ),
            CoreError::UnknownStatus {
                kind,
                status,
                allowed,
            } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_status",
                json!({"kind": kind, "status": status, "allowed": allowed}),
            ),
            CoreError::UnknownLinkKind(kind) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_link_kind",
                json!({"kind": kind}),
            ),
            CoreError::LinkDirection { kind, from, to } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "link_direction",
                json!({"kind": kind, "from": from, "to": to}),
            ),
            CoreError::CommentWithoutTarget => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "comment_without_target",
                json!({}),
            ),
            CoreError::Frozen(id) => (StatusCode::LOCKED, "frozen", json!({"id": id})),
            CoreError::FrozenInFolder(records) => (
                StatusCode::LOCKED,
                "frozen_in_folder",
                json!({"records": records}),
            ),
            CoreError::InvalidArgument(_) => {
                (StatusCode::BAD_REQUEST, "invalid_argument", json!({}))
            }
            CoreError::FileNeedsUpload => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "file_needs_upload",
                json!({}),
            ),
            CoreError::StorageOff => (StatusCode::SERVICE_UNAVAILABLE, "storage_off", json!({})),
            CoreError::UploadRefused => (StatusCode::FORBIDDEN, "upload_refused", json!({})),
            CoreError::UploadNotFinished(id) => (
                StatusCode::CONFLICT,
                "upload_not_finished",
                json!({"upload": id}),
            ),
            CoreError::QuotaFull(quota) => (
                StatusCode::INSUFFICIENT_STORAGE,
                "storage_full",
                json!({"used": quota.used, "quota": quota.quota}),
            ),
            CoreError::NotAvailableYet(what) => (
                StatusCode::NOT_IMPLEMENTED,
                "not_available_yet",
                json!({"feature": what}),
            ),
            CoreError::Db(error) => {
                return Self::internal(&error, "an API call hit a database error");
            }
        };
        Self::new(status, code, message, detail)
    }
}

pub struct ApiJson<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        match Json::<T>::from_request(request, state).await {
            Ok(Json(value)) => Ok(Self(value)),
            Err(rejection) => Err(ApiError::invalid_argument(body_problem(&rejection))),
        }
    }
}

fn body_problem(rejection: &JsonRejection) -> String {
    format!("the request body is not valid: {}", rejection.body_text())
}

pub struct ApiQuery<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        match Query::<T>::from_request_parts(parts, state).await {
            Ok(Query(value)) => Ok(Self(value)),
            Err(rejection) => Err(query_problem(&rejection)),
        }
    }
}

fn query_problem(rejection: &QueryRejection) -> ApiError {
    ApiError::invalid_argument(format!(
        "the query string is not valid: {}",
        rejection.body_text()
    ))
}

pub struct ApiPath<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned + Send> FromRequestParts<S> for ApiPath<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        match Path::<T>::from_request_parts(parts, state).await {
            Ok(Path(value)) => Ok(Self(value)),
            Err(rejection) => Err(path_problem(&rejection)),
        }
    }
}

fn path_problem(rejection: &PathRejection) -> ApiError {
    ApiError::invalid_argument(format!(
        "the address is not valid: {}",
        rejection.body_text()
    ))
}

pub async fn no_route() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "not_found",
        "no such route".to_string(),
        json!({}),
    )
}

pub async fn wrong_method() -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "this route does not take that method".to_string(),
        json!({}),
    )
}
