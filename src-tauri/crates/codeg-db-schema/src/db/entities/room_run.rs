use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "room_run")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub room_id: String,
    #[sea_orm(primary_key, auto_increment = false)]
    pub run_id: String,
    pub generation: i64,
    pub cycle_root_id: String,
    pub round_no: i64,
    pub state: String,
    pub max_rounds: i64,
    pub close_reason: Option<String>,
    pub control_outbox_json: String,
    pub created_at: String,
    pub finished_at: Option<String>,
    pub blind_state: String,
    pub blind_deadline_at: Option<String>,
    pub blind_participants_json: String,
    pub max_posts: i64,
    pub max_posts_per_member: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
