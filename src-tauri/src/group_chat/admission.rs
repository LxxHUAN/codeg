use super::*;
use crate::acp::{
    error::AcpError,
    prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia},
};
use std::sync::Arc;

#[derive(Clone)]
pub(crate) struct RoomAcpTarget {
    conn: DatabaseConnection,
    data_dir: PathBuf,
    pub(crate) conversation_id: i32,
    pub(crate) folder_id: i32,
    pub(crate) room_id: String,
    pub(crate) agent_type: String,
    pub(crate) external_id: Option<String>,
    pub(crate) binding_rev: Option<i64>,
    pub(crate) pinned_working_dir: Option<PathBuf>,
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
            binding_rev: None,
            pinned_working_dir: None,
        })
    }

    pub(crate) async fn lock(&self) -> Result<File, AppCommandError> {
        self.lock_binding().await.map(|(_, lock, _)| lock)
    }

    async fn lock_binding(&self) -> Result<(PathBuf, File, GroupChatRoom), AppCommandError> {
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
        let room = binding::recover_under_lock(
            &self.conn,
            &dir,
            read_room(&dir, &self.room_id).await.map_err(gone)?,
        )
        .await?;
        if let Some(rev) = self.binding_rev {
            binding::check_binding_rev(&room, rev)?;
        }
        if room.conversation_id != Some(self.conversation_id) {
            return Err(command_error(DbError::GroupChatSessionChanged));
        }
        let binding =
            verify_live_binding(&self.conn, &self.room_id, self.conversation_id, true).await?;
        if binding.folder_id != self.folder_id {
            return Err(command_error(DbError::GroupChatSessionChanged));
        }
        Ok((dir, lock, room))
    }

    pub(crate) async fn lock_for_working_dir(
        &self,
        working_dir: Option<&Path>,
    ) -> Result<File, AcpError> {
        let (_, lock, room) = self.lock_binding().await?;
        let working_dir = working_dir.ok_or(AcpError::GroupChatSessionChanged)?;
        let canonical = check_working_dir(&self.conn, &room, self.folder_id, working_dir).await?;
        if self
            .pinned_working_dir
            .as_ref()
            .is_some_and(|pinned| pinned != &canonical)
        {
            return Err(AcpError::GroupChatSessionChanged);
        }
        Ok(lock)
    }

    async fn pin_for_connection(&mut self, cwd: Option<&Path>) -> Result<File, AcpError> {
        let (_, lock, room) = self.lock_binding().await?;
        let cwd = cwd.ok_or(AcpError::GroupChatSessionChanged)?;
        let canonical = check_working_dir(&self.conn, &room, self.folder_id, cwd).await?;
        self.pinned_working_dir = Some(canonical);
        self.binding_rev = Some(room.binding_rev);
        Ok(lock)
    }

    /// Check and reserve with the same .room lock. Without the lease a
    /// second process could move the room after the final check but before
    /// an ordinary ACP prompt was sent.
    pub(crate) async fn lock_for_prompt(
        &mut self,
        cwd: Option<&Path>,
        connection_rev: i64,
        ordinary: bool,
    ) -> Result<(File, Option<PromptReceipt>), AcpError> {
        self.binding_rev = Some(connection_rev);
        let (dir, lock, room) = self.lock_binding().await?;
        let cwd = cwd.ok_or(AcpError::GroupChatSessionChanged)?;
        let canonical = check_working_dir(&self.conn, &room, self.folder_id, cwd).await?;
        if simplify_verbatim_path(cwd) != canonical {
            return Err(AcpError::GroupChatSessionChanged);
        }
        self.pinned_working_dir = Some(canonical);
        let receipt = if ordinary {
            let lease = send::RoomSendLease::acquire(dir, self.room_id.clone()).await?;
            Some(self.prompt_receipt(cwd.to_owned(), lease))
        } else {
            None
        };
        Ok((lock, receipt))
    }

    fn prompt_receipt(&self, cwd: PathBuf, lease: send::RoomSendLease) -> PromptReceipt {
        PromptReceipt {
            op_id: self.conversation_id.to_string(),
            room_source: Some(super::room_run::RoomRunSource {
                conn: self.conn.clone(),
                data_dir: self.data_dir.clone(),
                room_id: self.room_id.clone(),
            }),
            room_run: None,
            sink: Arc::new(OrdinaryRoomPrompt {
                target: self.clone(),
                cwd,
                _lease: lease,
            }),
        }
    }
}

pub(super) async fn check_working_dir(
    conn: &DatabaseConnection,
    room: &GroupChatRoom,
    folder_id: i32,
    working_dir: &Path,
) -> Result<PathBuf, AppCommandError> {
    let changed = || command_error(DbError::GroupChatSessionChanged);
    if room.folder_id.is_some_and(|id| id != folder_id) {
        return Err(changed());
    }
    let folder = folder_service::get_folder_by_id(conn, folder_id)
        .await?
        .ok_or_else(changed)?;
    if room.folder_id.is_some() && folder.kind != crate::db::entities::folder::FolderKind::Regular {
        return Err(changed());
    }
    let working_dir = working_dir.to_owned();
    let workspace = room.folder_id.and(room.workspace_path.clone());
    run_blocking(move || {
        let canonical = canonical_workspace(&working_dir).ok();
        let registered = canonical_workspace(Path::new(&folder.path)).ok();
        Ok(canonical
            .filter(|cwd| Some(cwd) == registered.as_ref())
            .map(|cwd| simplify_verbatim_path(&cwd))
            .filter(|cwd| workspace.is_none_or(|path| cwd == Path::new(&path))))
    })
    .await?
    .ok_or_else(changed)
}

struct OrdinaryRoomPrompt {
    target: RoomAcpTarget,
    cwd: PathBuf,
    _lease: send::RoomSendLease,
}

#[async_trait::async_trait]
impl PromptReceiptSink for OrdinaryRoomPrompt {
    fn holds_room_send_lease(&self) -> bool {
        true
    }

    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        self.target
            .lock_for_working_dir(Some(&self.cwd))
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
            if let Some(mut owned) = RoomAcpTarget::from_row(conn, data_dir, row) {
                let _lock = owned.pin_for_connection(working_dir).await?;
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
        if let Some(mut owned) = row.and_then(|row| RoomAcpTarget::from_row(conn, data_dir, row)) {
            let _lock = owned.pin_for_connection(working_dir).await?;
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
