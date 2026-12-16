mod m0001_init;

use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr, Statement};
use sea_orm_migration::prelude::*;
use thiserror::Error;

const REQUIRED_EXTENSIONS: [&str; 4] = ["pg_trgm", "unaccent", "pg_textsearch", "vector"];

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(m0001_init::Migration)]
    }
}

#[derive(Debug, Error)]
pub enum MissingExtensions {
    #[error(
        "missing Postgres extensions: {}; create them as a superuser, the diary role never runs CREATE EXTENSION",
        .0.join(", ")
    )]
    Missing(Vec<&'static str>),
    #[error("cannot list the installed Postgres extensions")]
    Query(#[source] DbErr),
}

pub async fn migrate(db: &DatabaseConnection) -> Result<(), DbErr> {
    Migrator::up(db, None).await
}

pub async fn check_extensions(db: &DatabaseConnection) -> Result<(), MissingExtensions> {
    check_extensions_on(db).await
}

async fn check_extensions_on<C: ConnectionTrait>(db: &C) -> Result<(), MissingExtensions> {
    let rows = db
        .query_all_raw(Statement::from_string(
            db.get_database_backend(),
            "SELECT extname FROM pg_extension",
        ))
        .await
        .map_err(MissingExtensions::Query)?;
    let mut installed = Vec::with_capacity(rows.len());
    for row in rows {
        installed.push(
            row.try_get_by_index::<String>(0)
                .map_err(MissingExtensions::Query)?,
        );
    }
    let missing: Vec<&'static str> = REQUIRED_EXTENSIONS
        .into_iter()
        .filter(|name| !installed.iter().any(|extension| extension == name))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(MissingExtensions::Missing(missing))
}
