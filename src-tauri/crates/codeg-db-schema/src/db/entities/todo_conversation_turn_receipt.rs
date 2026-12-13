use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "todo_conversation_turn_receipt")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub conversation_id: i32,
    #[sea_orm(primary_key, auto_increment = false)]
    pub turn_key: String,
    pub lineage_epoch: i64,
    pub outcome: Option<String>,
    pub reason: Option<String>,
    pub omitted_count: i32,
    #[sea_orm(column_type = "Text", nullable)]
    pub subgoal_map_json: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
impl ActiveModelBehavior for ActiveModel {}
