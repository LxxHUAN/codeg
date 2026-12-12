use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "delegation_workspace_lease")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub lease_id: i64,
    pub workspace_key: String,
    pub lease_group_id: Option<String>,
    pub holder_kind: String,
    pub holder_id: String,
    pub holder_task_id: Option<String>,
    pub mode: String,
    pub owner_instance: String,
    pub fence: i64,
    pub process_identity_json: Option<String>,
    pub heartbeat_at: String,
    pub released_at: Option<String>,
    pub created_at: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
