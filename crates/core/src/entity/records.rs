use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "records")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub kind: String,
    pub project: Option<Uuid>,
    pub created_at: TimeDateTimeWithTimeZone,
    pub author: Json,
    pub pinned: bool,
    pub frozen: bool,
    pub current_version_id: Option<Uuid>,
    pub claude_session: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
