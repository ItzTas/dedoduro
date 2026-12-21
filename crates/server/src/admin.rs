use crate::auth::{TOKEN_PREFIX, hash_token};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use dedoduro_core::clock::Clock;
use dedoduro_core::entity::{passkey_codes, tokens};
use dedoduro_core::error::CoreError;
use dedoduro_core::ids::{PendingId, TokenId};
use dedoduro_core::pending::{Approver, Outcome};
use dedoduro_core::secret::Secret;
use dedoduro_core::store::{Store, StoreConfig};
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder,
    Set, SqlErr,
};
use serde::Serialize;
use thiserror::Error;
use time::{Duration, OffsetDateTime};
use url::Url;
use uuid::Uuid;

const RANDOM_BYTES: usize = 32;
const CODE_LIFETIME: Duration = Duration::minutes(15);

#[derive(Debug, Error)]
pub enum AdminError {
    #[error("a token labelled {0:?} already exists")]
    LabelTaken(String),
    #[error("no active token labelled {0:?}")]
    NotFound(String),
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

fn random() -> Result<String, AdminError> {
    let mut bytes = [0u8; RANDOM_BYTES];
    getrandom::fill(&mut bytes).map_err(AdminError::Random)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub async fn create_token(
    database: &DatabaseConnection,
    clock: &Clock,
    label: &str,
) -> Result<Secret, AdminError> {
    let token = format!("{TOKEN_PREFIX}{}", random()?);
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
    let result = tokens::Entity::update_many()
        .col_expr(tokens::Column::RevokedAt, Expr::value(clock()))
        .filter(tokens::Column::Label.eq(label))
        .filter(tokens::Column::RevokedAt.is_null())
        .exec(database)
        .await?;
    if result.rows_affected == 0 {
        return Err(AdminError::NotFound(label.to_owned()));
    }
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

pub async fn passkey_code(
    database: &DatabaseConnection,
    clock: &Clock,
    public_url: &Url,
) -> Result<(Secret, Url), AdminError> {
    let code = random()?;
    passkey_codes::ActiveModel {
        id: Set(Uuid::now_v7()),
        hash: Set(hash_token(&code)),
        expires_at: Set(clock() + CODE_LIFETIME),
        used_at: Set(None),
    }
    .insert(database)
    .await?;
    let mut link = public_url.clone();
    link.set_path(&format!(
        "{}/passkey/register",
        public_url.path().trim_end_matches('/')
    ));
    link.query_pairs_mut().clear().append_pair("code", &code);
    Ok((Secret::new(code), link))
}

pub async fn confirm(
    database: &DatabaseConnection,
    clock: &Clock,
    id: PendingId,
) -> Result<Outcome, CoreError> {
    Store::new(database.clone(), clock.clone(), StoreConfig::default())
        .approve(id, Approver::Container)
        .await
}
