use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "todo_attachment")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub goal_id: String,
    pub kind: String,
    pub storage_mode: String,
    pub display_name: String,
    #[sea_orm(column_type = "Text")]
    pub original_path: String,
    #[sea_orm(column_type = "Text")]
    pub stored_path: Option<String>,
    pub size_bytes: Option<i64>,
    pub include_in_dispatch: bool,
    pub created_at: DateTimeUtc,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(belongs_to = "super::todo_goal::Entity", from = "Column::GoalId", to = "super::todo_goal::Column::Id", on_delete = "Cascade")]
    Goal,
}

impl Related<super::todo_goal::Entity> for Entity {
    fn to() -> RelationDef { Relation::Goal.def() }
}

impl ActiveModelBehavior for ActiveModel {}
