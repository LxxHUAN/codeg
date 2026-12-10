use std::collections::HashSet;

use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect};
use serde::{Deserialize, Serialize};

use crate::db::{entities::folder, error::DbError};

/// The order of the inputs to `resolve` is the policy precedence order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoOwnerSource {
    ExplicitUser,
    RoomOrDispatchRegularProject,
    LinkedGoalProject,
    UnassignedBucket,
}

impl TodoOwnerSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitUser => "explicit_user",
            Self::RoomOrDispatchRegularProject => "room_or_dispatch_regular_project",
            Self::LinkedGoalProject => "linked_goal_project",
            Self::UnassignedBucket => "unassigned_bucket",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TodoOwnership {
    pub folder_id: Option<i32>,
    pub source: TodoOwnerSource,
}

fn pick(candidates: [Option<i32>; 3], regular: &HashSet<i32>) -> TodoOwnership {
    use TodoOwnerSource::*;
    for (id, source) in candidates.into_iter().zip([
        ExplicitUser,
        RoomOrDispatchRegularProject,
        LinkedGoalProject,
    ]) {
        if let Some(id) = id.filter(|id| regular.contains(id)) {
            return TodoOwnership {
                folder_id: Some(id),
                source,
            };
        }
    }
    TodoOwnership {
        folder_id: None,
        source: UnassignedBucket,
    }
}

pub async fn resolve(
    conn: &impl ConnectionTrait,
    explicit_user: Option<i32>,
    room_or_dispatch: Option<i32>,
    linked_goal: Option<i32>,
) -> Result<TodoOwnership, DbError> {
    let candidates = [explicit_user, room_or_dispatch, linked_goal];
    let ids: HashSet<_> = candidates.into_iter().flatten().collect();
    if ids.is_empty() {
        return Ok(pick(candidates, &ids));
    }
    let regular = folder::Entity::find()
        .filter(folder::Column::Id.is_in(ids))
        .filter(folder::Column::Kind.eq(folder::FolderKind::Regular))
        .filter(folder::Column::DeletedAt.is_null())
        .select_only()
        .column(folder::Column::Id)
        .into_tuple::<i32>()
        .all(conn)
        .await?
        .into_iter()
        .collect();
    Ok(pick(candidates, &regular))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todo_ownership_uses_first_live_regular_candidate_in_all_combinations() {
        use TodoOwnerSource::*;
        let sources = [
            ExplicitUser,
            RoomOrDispatchRegularProject,
            LinkedGoalProject,
        ];
        let regular = HashSet::from([1, 2, 3]);
        for a in [None, Some(1), Some(10)] {
            for b in [None, Some(2), Some(20)] {
                for c in [None, Some(3), Some(30)] {
                    let candidates = [a, b, c];
                    let valid = candidates
                        .iter()
                        .position(|id| id.is_some_and(|id| id < 10));
                    assert_eq!(
                        pick(candidates, &regular),
                        TodoOwnership {
                            folder_id: valid.and_then(|i| candidates[i]),
                            source: valid.map_or(UnassignedBucket, |i| sources[i]),
                        }
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn todo_ownership_excludes_chat_personal_and_deleted_projects() {
        use crate::db::service::folder_service;
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let chat = folder_service::add_chat_folder(&db.conn, "/todo-chat")
            .await
            .unwrap();
        let deleted = folder_service::add_chat_folder(&db.conn, "/todo-deleted")
            .await
            .unwrap();
        let personal = folder_service::add_chat_folder(&db.conn, "/todo-personal")
            .await
            .unwrap();
        let project = folder_service::add_chat_folder(&db.conn, "/todo-project")
            .await
            .unwrap();
        use sea_orm::sea_query::Expr;
        folder::Entity::update_many()
            .filter(folder::Column::Id.eq(personal.id))
            .col_expr(folder::Column::Kind, Expr::value("personal"))
            .exec(&db.conn)
            .await
            .unwrap();
        folder::Entity::update_many()
            .filter(folder::Column::Id.is_in([deleted.id, project.id]))
            .col_expr(folder::Column::Kind, Expr::value("regular"))
            .exec(&db.conn)
            .await
            .unwrap();
        folder::Entity::update_many()
            .filter(folder::Column::Id.eq(deleted.id))
            .col_expr(folder::Column::DeletedAt, Expr::value(chrono::Utc::now()))
            .exec(&db.conn)
            .await
            .unwrap();
        assert_eq!(
            resolve(&db.conn, Some(chat.id), Some(deleted.id), Some(project.id))
                .await
                .unwrap(),
            TodoOwnership {
                folder_id: Some(project.id),
                source: TodoOwnerSource::LinkedGoalProject
            }
        );
        assert_eq!(
            resolve(&db.conn, Some(personal.id), Some(chat.id), Some(deleted.id))
                .await
                .unwrap()
                .source,
            TodoOwnerSource::UnassignedBucket
        );
    }
}
