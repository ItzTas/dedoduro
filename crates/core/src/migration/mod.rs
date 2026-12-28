use sea_orm::{ConnectionTrait, DatabaseConnection, DbErr, Statement};
use sea_orm_migration::prelude::*;
use thiserror::Error;

const REQUIRED_EXTENSIONS: [&str; 4] = ["pg_trgm", "unaccent", "pg_textsearch", "vector"];
const MIGRATIONS: [SqlMigration; 10] = [
    SqlMigration::new("m0001_catalog", include_str!("m0001_catalog.sql")),
    SqlMigration::new("m0002_records", include_str!("m0002_records.sql")),
    SqlMigration::new("m0003_rules", include_str!("m0003_rules.sql")),
    SqlMigration::new(
        "m0004_links_and_events",
        include_str!("m0004_links_and_events.sql"),
    ),
    SqlMigration::new("m0005_auth", include_str!("m0005_auth.sql")),
    SqlMigration::new("m0006_search", include_str!("m0006_search.sql")),
    SqlMigration::new("m0007_attachments", include_str!("m0007_attachments.sql")),
    SqlMigration::new("m0008_reminders", include_str!("m0008_reminders.sql")),
    SqlMigration::new("m0009_oauth", include_str!("m0009_oauth.sql")),
    SqlMigration::new("m0010_archive", include_str!("m0010_archive.sql")),
];

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        MIGRATIONS
            .into_iter()
            .map(|migration| Box::new(migration) as Box<dyn MigrationTrait>)
            .collect()
    }
}

#[derive(Clone, Copy)]
struct SqlMigration {
    name: &'static str,
    sql: &'static str,
}

impl SqlMigration {
    const fn new(name: &'static str, sql: &'static str) -> Self {
        Self { name, sql }
    }
}

impl MigrationName for SqlMigration {
    fn name(&self) -> &str {
        self.name
    }
}

#[async_trait::async_trait]
impl MigrationTrait for SqlMigration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(self.sql)
            .await?;
        Ok(())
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
    check_extensions(db)
        .await
        .map_err(|error| DbErr::Custom(error.to_string()))?;
    Migrator::up(db, None).await
}

pub async fn check_extensions(db: &DatabaseConnection) -> Result<(), MissingExtensions> {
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
