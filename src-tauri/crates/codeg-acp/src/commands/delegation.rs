//! Shared, read-only delegation capability snapshot. Settings writes and
//! their transaction stay in the desktop/server command layer.

use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};

use crate::app_error::AppCommandError;

pub const KEY_DELEGATION_ENABLED: &str = "delegation.enabled";
pub const FOLLOWUP_TOOLS_KEY: &str = "delegation_followup_tools";
pub const DESIRED_FEATURES_REV_KEY: &str = "delegation.desired_features_rev";

pub async fn delegation_features(
    conn: &impl ConnectionTrait,
) -> Result<(Option<bool>, bool, u64), AppCommandError> {
    use crate::db::entities::app_metadata::{Column, Entity};
    let rows = Entity::find()
        .filter(Column::Key.is_in([
            KEY_DELEGATION_ENABLED,
            FOLLOWUP_TOOLS_KEY,
            DESIRED_FEATURES_REV_KEY,
        ]))
        .filter(Column::DeletedAt.is_null())
        .all(conn)
        .await
        .map_err(crate::db::error::DbError::from)?;
    let mut enabled = None;
    let mut followup = false;
    let mut rev = 0;
    for row in rows {
        match row.key.as_str() {
            KEY_DELEGATION_ENABLED => enabled = Some(row.value == "true"),
            FOLLOWUP_TOOLS_KEY => followup = row.value == "true",
            DESIRED_FEATURES_REV_KEY => rev = row.value.parse().unwrap_or_default(),
            _ => {}
        }
    }
    Ok((enabled, followup, rev))
}
