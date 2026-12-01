use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "todo_goal")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub title: String,
    #[sea_orm(column_type = "Text")]
    pub description_md: String,
    #[sea_orm(column_type = "Text")]
    pub subgoals_md: String,
    pub status: String,
    pub origin: String,
    #[sea_orm(column_type = "Text")]
    pub locked_fields_json: String,
    pub rev: i32,
    pub write_version: i64,
    pub priority: String,
    pub folder_id: Option<i32>,
    pub color: String,
    pub due_date: Option<String>,
    pub pinned: bool,
    #[sea_orm(column_type = "Text")]
    pub tags_json: String,
    pub md_sync_enabled: bool,
    #[sea_orm(column_type = "Text")]
    pub md_sync_path: Option<String>,
    pub md_last_synced_at: Option<DateTimeUtc>,
    pub sort_order: i32,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(has_many = "super::todo_attachment::Entity")]
    Attachments,
}

impl Related<super::todo_attachment::Entity> for Entity {
    fn to() -> RelationDef { Relation::Attachments.def() }
}

impl ActiveModelBehavior for ActiveModel {}
