use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "todo_conversation_state")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub conversation_id: i32,
    pub tracking_enabled: bool,
    pub active_goal_id: Option<String>,
    pub last_synced_turn_key: Option<String>,
    pub lineage_epoch: i64,
    pub policy: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub policy_origin: Option<String>,
    pub owner_folder_id: Option<i32>,
    pub owner_source: Option<String>,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
impl ActiveModelBehavior for ActiveModel {}
