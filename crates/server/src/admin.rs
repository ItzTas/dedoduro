use crate::auth::{TOKEN_PREFIX, hash_token};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use dedoduro_core::clock::Clock;
use dedoduro_core::entity::tokens;
use dedoduro_core::ids::TokenId;
use dedoduro_core::secret::Secret;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
    Set, SqlErr,
};
use serde::Serialize;
use thiserror::Error;
use time::OffsetDateTime;

const TOKEN_BYTES: usize = 32;

#[derive(Debug, Error)]
pub enum AdminError {
    #[error("a token labelled {0:?} already exists")]
    LabelTaken(String),
    #[error("no token is labelled {0:?}")]
    NotFound(String),
    #[error("the token labelled {0:?} is already revoked")]
    AlreadyRevoked(String),
    #[error("the system cannot provide random bytes")]
    Random(#[source] getrandom::Error),
    #[error("database error")]
    Database(#[from] DbErr),
}

#[derive(Serialize)]
pub struct TokenInfo {
    pub label: String,
    pub client: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub revoked_at: Option<OffsetDateTime>,
}

impl From<tokens::Model> for TokenInfo {
    fn from(row: tokens::Model) -> Self {
        Self {
            label: row.label,
            client: row.client,
            created_at: row.created_at,
            last_used_at: row.last_used_at,
            revoked_at: row.revoked_at,
        }
    }
}

pub async fn create_token(
    database: &DatabaseConnection,
    clock: &Clock,
    label: &str,
) -> Result<Secret, AdminError> {
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes).map_err(AdminError::Random)?;
    let token = format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
    let row = tokens::ActiveModel {
        id: Set(TokenId::new().into()),
        label: Set(label.to_owned()),
        hash: Set(hash_token(&token)),
        client: Set(None),
        created_at: Set(clock()),
        last_used_at: Set(None),
        revoked_at: Set(None),
    };
    match row.insert(database).await {
        Ok(_) => Ok(Secret::new(token)),
        Err(error) if matches!(error.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) => {
            Err(AdminError::LabelTaken(label.to_owned()))
        }
        Err(error) => Err(error.into()),
    }
}

pub async fn revoke_token(
    database: &DatabaseConnection,
    clock: &Clock,
    label: &str,
) -> Result<(), AdminError> {
    let row = tokens::Entity::find()
        .filter(tokens::Column::Label.eq(label))
        .one(database)
        .await?
        .ok_or_else(|| AdminError::NotFound(label.to_owned()))?;
    if row.revoked_at.is_some() {
        return Err(AdminError::AlreadyRevoked(label.to_owned()));
    }
    tokens::Entity::update_many()
        .col_expr(tokens::Column::RevokedAt, Expr::value(clock()))
        .filter(tokens::Column::Id.eq(row.id))
        .exec(database)
        .await?;
    Ok(())
}

pub async fn list_tokens(database: &DatabaseConnection) -> Result<Vec<TokenInfo>, DbErr> {
    let rows = tokens::Entity::find()
        .order_by_asc(tokens::Column::CreatedAt)
        .order_by_asc(tokens::Column::Label)
        .all(database)
        .await?;
    Ok(rows.into_iter().map(TokenInfo::from).collect())
}
