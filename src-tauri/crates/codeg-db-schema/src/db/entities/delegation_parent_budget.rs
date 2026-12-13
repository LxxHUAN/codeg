use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "delegation_parent_budget")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub parent_conversation_id: i32,
    #[sea_orm(primary_key, auto_increment = false)]
    pub parent_scope_id: String,
    pub budget_used: i64,
    pub budget_limit: i64,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
