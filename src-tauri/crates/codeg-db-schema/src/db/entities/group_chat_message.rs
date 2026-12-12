use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "group_chat_message")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub message_id: String,
    pub room_id: String,
    pub run_id: String,
    pub round_no: i64,
    pub seq: Option<i64>,
    pub visibility: String,
    pub sender_kind: String,
    pub member_id: Option<String>,
    pub sender_snapshot_json: String,
    pub agent_type: Option<String>,
    pub kind: String,
    pub body_md: String,
    pub mentions_json: String,
    pub source_conversation_id: Option<i32>,
    pub source_turn_key: Option<String>,
    pub reply_to_seq: Option<i64>,
    pub artifact_ref: Option<String>,
    pub task_id: Option<String>,
    pub idempotency_key: String,
    pub request_hash: String,
    pub created_at: String,
    pub published_at: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
