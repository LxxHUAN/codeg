use serde::Serialize;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoUndoConflict {
    pub goal_id: Option<String>,
    pub reason: &'static str,
    pub expected_rev: Option<i64>,
    pub current_rev: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Database(#[from] sea_orm::DbErr),
    #[error("migration error: {0}")]
    Migration(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("validation error: {0}")]
    Validation(String),
    /// A write that another row's claim on a unique key makes impossible, and
    /// that no retry can resolve — as opposed to the transient contention
    /// `Database` usually carries. Distinct because the caller's correct
    /// response differs: it must ABANDON the operation rather than retry it or
    /// treat it as a benign no-op.
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("TODO goal {0} was changed by another writer")]
    TodoVersionConflict(String),
    #[error("The TODO turn could not be undone because its changes are no longer safe to revert")]
    UndoConflict(Vec<TodoUndoConflict>),
    #[error(
        "The workspace overlaps an active lease. Use an isolated worktree or wait for release."
    )]
    WorkspaceLeaseConflict(serde_json::Value),
    #[error("The parent delegation budget is exhausted")]
    ParentBudgetExhausted,
    #[error("The parent is at delegation capacity")]
    ParentAtCapacity,
    #[error("This group chat is being deleted")]
    RoomDeleting,
    #[error("Timed out waiting for the group chat room lock")]
    RoomLockTimeout,
    #[error("The group chat conversation binding changed. Reopen the room and retry.")]
    GroupChatSessionChanged,
    #[error("Close all other running Codeg instances using this data directory, then retry the restore.")]
    RestoreSessionBusy,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub fn sqlite_extended_code(error: &sea_orm::DbErr) -> Option<i32> {
    use sea_orm::{sqlx::Error, DbErr, RuntimeErr};

    match error {
        DbErr::Exec(RuntimeErr::SqlxError(error)) | DbErr::Query(RuntimeErr::SqlxError(error)) => {
            let Error::Database(error) = error.as_ref() else {
                return None;
            };
            error.code()?.parse().ok()
        }
        _ => None,
    }
}

impl Serialize for DbError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}
