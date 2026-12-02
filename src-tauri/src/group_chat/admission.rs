use super::*;
use crate::acp::{
    error::AcpError,
    prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia},
};
use std::sync::Arc;

pub(crate) struct RoomAcpTarget {
    conn: DatabaseConnection,
    data_dir: PathBuf,
    pub(crate) conversation_id: i32,
    pub(crate) folder_id: i32,
    pub(crate) room_id: String,
    pub(crate) agent_type: String,
    pub(crate) external_id: Option<String>,
}

impl RoomAcpTarget {
    fn from_row(
        conn: &DatabaseConnection,
        data_dir: &Path,
        row: conversation::Model,
    ) -> Option<Self> {
        Some(Self {
            conn: conn.clone(),
            data_dir: data_dir.to_owned(),
            conversation_id: row.id,
            folder_id: row.folder_id,
            room_id: row.group_room_id?,
            agent_type: row.agent_type,
            external_id: row.external_id,
        })
    }

    pub(crate) async fn lock(&self) -> Result<File, AppCommandError> {
        let gone = |error: AppCommandError| {
            if matches!(error.code, AppErrorCode::NotFound) {
                command_error(DbError::RoomDeleting)
            } else {
                error
            }
        };
        let (dir, lock) = lock_registered_room(&self.data_dir, &self.room_id)
            .await
            .map_err(gone)?;
        let room = read_room(&dir, &self.room_id).await.map_err(gone)?;
        require_active(&room).map_err(command_error)?;
        if room.conversation_id != Some(self.conversation_id) {
            return Err(command_error(DbError::GroupChatSessionChanged));
        }
        let binding =
            verify_live_binding(&self.conn, &self.room_id, self.conversation_id, true).await?;
        if binding.folder_id != self.folder_id {
            return Err(command_error(DbError::GroupChatSessionChanged));
        }
        Ok(lock)
    }

    pub(crate) async fn lock_for_working_dir(
        &self,
        working_dir: Option<&Path>,
    ) -> Result<File, AcpError> {
        let lock = self.lock().await?;
        let working_dir = working_dir
            .filter(|path| path.is_absolute())
            .ok_or(AcpError::GroupChatSessionChanged)?
            .to_owned();
        let folder = folder_service::get_folder_by_id(&self.conn, self.folder_id)
            .await
            .map_err(command_error)?
            .ok_or(AcpError::GroupChatSessionChanged)?;
        let same_dir = run_blocking(move || {
            let saved = Path::new(&folder.path);
            Ok(saved.is_absolute()
                && matches!(
                    (working_dir.canonicalize(), saved.canonicalize()),
                    (Ok(requested), Ok(saved)) if requested == saved && saved.is_dir()
                ))
        })
        .await?;
        if !same_dir {
            return Err(AcpError::GroupChatSessionChanged);
        }
        Ok(lock)
    }

    pub(crate) fn into_prompt_receipt(self) -> PromptReceipt {
        PromptReceipt {
            op_id: self.conversation_id.to_string(),
            sink: Arc::new(self),
        }
    }
}

#[async_trait::async_trait]
impl PromptReceiptSink for RoomAcpTarget {
    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        self.lock()
            .await
            .map(drop)
            .map_err(|error| error.to_string())
    }

    async fn received(&self, _op_id: &str, _via: ReceiptVia) {}

    async fn not_sent(&self, _op_id: &str, _reason: &str) {}
}

pub(crate) async fn owned_acp_target(
    conn: &DatabaseConnection,
    data_dir: &Path,
    id: i32,
) -> Result<Option<RoomAcpTarget>, AppCommandError> {
    let row = conversation::Entity::find_by_id(id)
        .one(conn)
        .await
        .map_err(DbError::from)?;
    Ok(row.and_then(|row| RoomAcpTarget::from_row(conn, data_dir, row)))
}

pub(crate) async fn acp_connect_target(
    conn: &DatabaseConnection,
    data_dir: &Path,
    id: Option<i32>,
    agent: AgentType,
    session_id: Option<&str>,
    working_dir: Option<&str>,
) -> Result<Option<RoomAcpTarget>, AcpError> {
    let session_id = session_id.filter(|id| !id.is_empty());
    let working_dir = working_dir.map(Path::new);
    let mut target = None;
    let mut session_checked = false;
    if let Some(id) = id.filter(|id| *id > 0) {
        if let Some(row) = conversation::Entity::find_by_id(id)
            .one(conn)
            .await
            .map_err(|error| command_error(error.into()))?
        {
            let agent_matches = row.agent_type == agent.as_wire();
            let saved_session = row.external_id.as_deref();
            let session_matches = saved_session.is_none_or(|saved| session_id == Some(saved));
            let matched_session = saved_session.is_some() && session_matches;
            if let Some(owned) = RoomAcpTarget::from_row(conn, data_dir, row) {
                let _lock = owned.lock_for_working_dir(working_dir).await?;
                if !agent_matches || !session_matches {
                    return Err(AcpError::GroupChatSessionChanged);
                }
                session_checked = matched_session;
                target = Some(owned);
            }
        }
    }
    // A resuming client may omit the row id (or give an unrelated one).
    if let Some(session_id) = session_id.filter(|_| !session_checked) {
        let row = conversation::Entity::find()
            .filter(conversation::Column::AgentType.eq(agent.as_wire().into_owned()))
            .filter(conversation::Column::ExternalId.eq(session_id))
            .filter(conversation::Column::GroupRoomId.is_not_null())
            .one(conn)
            .await
            .map_err(|error| command_error(error.into()))?;
        if let Some(owned) = row.and_then(|row| RoomAcpTarget::from_row(conn, data_dir, row)) {
            let _lock = owned.lock_for_working_dir(working_dir).await?;
            if id.is_some_and(|id| id > 0 && id != owned.conversation_id) {
                return Err(AcpError::GroupChatSessionChanged);
            }
            target = Some(owned);
        }
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;

    #[tokio::test]
    async fn group_chat_acp_requires_the_session_id_after_first_bind() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path();
        let db = fresh_in_memory_db().await;
        let room = test_prompt_room(data, None, None);
        let binding = ensure_group_chat_binding(
            db.conn.clone(),
            EventEmitter::Noop,
            data.to_owned(),
            room.id,
        )
        .await
        .unwrap();
        let cid = binding.conversation_id;
        let cwd = Path::new(&binding.working_dir).join(".");
        let connect = |id, session_id: Option<&'static str>| {
            acp_connect_target(
                &db.conn,
                data,
                id,
                AgentType::Codex,
                session_id,
                cwd.to_str(),
            )
        };
        assert!(matches!(connect(Some(cid), None).await, Ok(Some(_))));

        assert!(
            claim_agent_session(&db.conn, cid, binding.folder_id, AgentType::Codex, "saved")
                .await
                .unwrap()
        );
        for session_id in [None, Some("")] {
            assert!(matches!(
                connect(Some(cid), session_id).await,
                Err(AcpError::GroupChatSessionChanged)
            ));
        }
        for id in [Some(cid), None] {
            assert!(matches!(connect(id, Some("saved")).await, Ok(Some(_))));
        }
    }
}
