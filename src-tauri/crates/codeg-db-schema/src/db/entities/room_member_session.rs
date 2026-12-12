use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "room_member_session")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub binding_id: String,
    pub room_id: String,
    pub member_id: String,
    pub conversation_id: i32,
    pub ownership: String,
    pub session_epoch: i64,
    pub last_seen_seq: i64,
    pub created_at: String,
    pub retired_at: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
