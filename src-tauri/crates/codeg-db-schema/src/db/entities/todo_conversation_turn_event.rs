use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "todo_conversation_turn_event")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub conversation_id: i32,
    pub turn_key: String,
    pub goal_id: Option<String>,
    pub relation: String,
    pub source: String,
    pub summary: String,
    #[sea_orm(column_type = "Text")]
    pub ops_json: String,
    #[sea_orm(column_type = "Text")]
    pub skipped_locked_json: String,
    #[sea_orm(column_type = "Text")]
    pub before_snapshot_json: String,
    pub lineage_epoch: i64,
    pub omitted_count: i32,
    #[sea_orm(column_type = "Text", nullable)]
    pub undo_after_versions_json: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub undo_result_json: Option<String>,
    pub reverted_at: Option<DateTimeUtc>,
    pub created_at: DateTimeUtc,
    pub schema_version: i32,
    pub after_snapshot_json: Option<String>,
    pub context_omitted_json: Option<String>,
    pub skipped_locked_preview_json: Option<String>,
    pub source_turn_key: Option<String>,
    pub review_state: String,
    pub reviewed_at: Option<String>,
    pub reviewed_by: Option<String>,
    pub review_signature: Option<String>,
    pub goal_id_snapshot: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
impl ActiveModelBehavior for ActiveModel {}
