use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "room_delivery_receipt")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub receipt_id: String,
    pub room_id: String,
    pub run_id: String,
    pub round_no: i64,
    pub target_member_id: String,
    pub request_id: String,
    pub request_hash: String,
    pub origin: String,
    pub status: String,
    pub binding_rev: i64,
    pub binding_id: Option<String>,
    pub session_epoch: Option<i64>,
    pub turn_key: Option<String>,
    pub turn_grant_hash: Option<Vec<u8>>,
    pub turn_granted_at: Option<String>,
    pub task_id: Option<String>,
    pub source_message_id: Option<String>,
    pub source_member_id: Option<String>,
    pub parent_trigger_id: Option<String>,
    pub hop_depth: i64,
    pub policy_rev: Option<i64>,
    pub turn_granted_policy_rev: Option<i64>,
    pub pair_low: Option<String>,
    pub pair_high: Option<String>,
    pub trigger_seq: Option<i64>,
    pub context_from_seq: Option<i64>,
    pub context_through_seq: Option<i64>,
    pub confirmed_at: Option<String>,
    pub collect_steering_at: Option<String>,
    pub attempt_epoch: i64,
    pub owner_instance: Option<String>,
    pub lease_ref: Option<i64>,
    pub lease_fence: Option<i64>,
    pub expires_at: Option<String>,
    pub reason_code: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
