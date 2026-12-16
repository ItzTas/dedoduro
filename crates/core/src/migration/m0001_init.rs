use super::check_extensions_on;
use sea_orm_migration::prelude::*;

const SCHEMA: &str = include_str!("m0001_init.sql");

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let connection = manager.get_connection();
        check_extensions_on(connection)
            .await
            .map_err(|error| DbErr::Custom(error.to_string()))?;
        connection.execute_unprepared(SCHEMA).await?;
        Ok(())
    }
}
