use crate::secret::Secret;
use sea_orm::{Database, DatabaseConnection};
use thiserror::Error;

#[derive(Debug, Error)]
#[error("cannot connect to the database")]
pub struct ConnectError;

pub async fn connect(url: &Secret) -> Result<DatabaseConnection, ConnectError> {
    Database::connect(url.expose())
        .await
        .map_err(|_| ConnectError)
}
