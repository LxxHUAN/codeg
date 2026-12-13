use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "todo_goal_tombstone")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub goal_id: String,
    pub folder_id: Option<i32>,
    pub title: String,
    pub status: String,
    pub snapshot_json: String,
    pub deleted_at: String,
    pub expires_at: String,
    pub deleted_by: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
