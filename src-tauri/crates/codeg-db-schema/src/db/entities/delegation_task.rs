use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "delegation_task")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub task_id: String,
    pub parent_conversation_id: i32,
    pub parent_turn_key: String,
    pub parent_tool_use_id: Option<String>,
    pub child_conversation_id: Option<i32>,
    pub child_turn_key: Option<String>,
    pub agent_type: String,
    pub assistant_snapshot: Option<String>,
    pub room_id: Option<String>,
    pub run_id: Option<String>,
    pub generation: Option<i64>,
    pub workspace_key: Option<String>,
    pub relation: String,
    pub root_task_id: String,
    pub previous_task_id: Option<String>,
    pub retry_of: Option<String>,
    pub retry_hops_used: i64,
    pub retry_hops: i64,
    pub child_transcript_tip: Option<String>,
    pub request_id: Option<String>,
    pub request_hash: Option<String>,
    pub attempt_epoch: i64,
    pub status: String,
    pub stop_reason: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub result_text: Option<String>,
    pub result_state: String,
    pub result_bytes: Option<i64>,
    pub truncated: bool,
    pub result_progress_json: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub released_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub parent_scope_id: Option<String>,
    pub task_spec_json: Option<String>,
    pub auth_scope_json: Option<String>,
    pub parent_task_id: Option<String>,
    pub owner_instance: Option<String>,
    pub execution_identity_json: Option<String>,
    pub requested_mode: Option<String>,
    pub effective_mode: Option<String>,
    pub downgrade_reason: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
