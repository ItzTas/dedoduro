use crate::model::Category;
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "record_current")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub record_id: Uuid,
    pub project: Option<Uuid>,
    pub kind: String,
    pub path: Option<String>,
    pub name: Option<String>,
    pub title: Option<String>,
    pub status: Option<String>,
    pub category: Option<Category>,
    #[sea_orm(column_name = "type")]
    pub type_name: Option<String>,
    pub pinned: bool,
    pub frozen: bool,
    pub updated_at: TimeDateTimeWithTimeZone,
    pub search_text: String,
    pub trgm_text: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
