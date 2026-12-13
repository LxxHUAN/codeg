use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "group_chat_room_state")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub room_id: String,
    pub state_rev: i64,
    pub updated_at: String,
    pub delete_projects_json: Option<String>,
    pub lifecycle: String,
    pub binding_rev: i64,
    pub folder_id: Option<i32>,
    pub workspace_path: Option<String>,
    pub wiki_workspace_path: Option<String>,
    pub config_json: String,
    pub legacy_history_ref_json: Option<String>,
    pub last_public_seq: i64,
    pub allow_member_mentions: bool,
    pub mention_policy_rev: i64,
    pub mention_enable_after_seq: i64,
    pub max_mentions_per_post: i32,
    pub max_mention_hops: i32,
    pub max_member_triggers_per_round: i32,
    pub max_member_triggers_per_run: i32,
    pub pending_cleanup_json: String,
    pub deleted_at: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
