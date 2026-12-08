//! Durable idempotency and task.md publication for structured group prompts.

use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Serialize};

use super::*;
use crate::{
    acp::{
        agent_mentions::render_operation_frame,
        prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia},
    },
    models::group_chat::{
        GroupChatPromptContext, GroupChatSendReceipt, GroupChatSendStatus,
        MENTION_MEMBERS_REMOVED_KEY,
    },
};

use GroupChatSendStatus::{Attempted, DeliveryUnknown, NotSent, Queued, Received, Rejected};

pub(crate) struct GroupChatPromptSource {
    pub(crate) data_dir: PathBuf,
    pub(crate) context: GroupChatPromptContext,
    pub(crate) web: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct RoomReceipts {
    sends: BTreeMap<String, GroupChatSendReceipt>,
    publication: Option<Publication>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    superseded_publications: Vec<Publication>,
}

impl RoomReceipts {
    fn keep_publication(&mut self, token: &str) {
        if self
            .publication
            .take_if(|write| write.token == token)
            .is_some()
        {
            self.superseded_publications.clear();
        } else if let Some(index) = self
            .superseded_publications
            .iter()
            .position(|write| write.token == token)
        {
            // The following snapshot already holds this publication's bytes.
            // A confirmed or possibly delivered task ends the rollback chain.
            self.superseded_publications.drain(..=index);
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Publication {
    token: String,
    digest: [u8; 32],
    previous: Option<Vec<u8>>,
}

#[derive(Clone)]
struct Operation {
    dir: PathBuf,
    room_id: String,
    token: String,
}

pub(crate) struct GroupChatPrompt {
    operation: Operation,
    conversation_id: i32,
    db: DatabaseConnection,
    data_dir: PathBuf,
    web: bool,
    binding_rev: i64,
    working_dir: Option<PathBuf>,
    task_content: String,
    mention_member_ids: Option<Vec<String>>,
    lease: Option<File>,
}

impl Operation {
    fn receipt_file(&self) -> PathBuf {
        PathBuf::from(format!(".send-{}.json", room_key(&self.room_id)))
    }

    fn lease_file(&self) -> PathBuf {
        self.dir.join(format!(
            "{}{}.lock",
            sender_prefix(&self.room_id),
            room_key(&self.token)
        ))
    }

    async fn lock(&self) -> Result<File, AppCommandError> {
        let file = match open_room_for_mutation(&self.dir, &self.room_id).await {
            Err(error) if matches!(error.code, AppErrorCode::NotFound) => {
                let op = self.clone();
                // Older receipts may outlive their room and predate room locks.
                run_blocking(move || {
                    if missing(checked_child_entry(&op.dir.join(op.receipt_file())))?.is_none() {
                        return Err(room_not_found(&op.room_id));
                    }
                    open_lock_file(&room_lock_path(&op.dir, &op.room_id))
                })
                .await?
            }
            result => result?,
        };
        wait_for_lock(file, ROOM_LOCK_WAIT)
            .await
            .map_err(command_error)
    }

    fn has_live_sender(&self) -> Result<bool, DbError> {
        live_sender_lease(&self.lease_file())
    }

    fn read(&self) -> Result<RoomReceipts, DbError> {
        match missing(open_checked_file(&self.dir, &self.receipt_file()))? {
            Some((_, file)) => Ok(serde_json::from_reader(file).map_err(io::Error::from)?),
            None => Ok(RoomReceipts::default()),
        }
    }

    fn save(&self, receipts: &RoomReceipts) -> Result<(), DbError> {
        let bytes = serde_json::to_vec(receipts).map_err(io::Error::from)?;
        atomic_write(&self.dir.join(self.receipt_file()), &bytes)
    }

    fn resolve_locked(
        &self,
        status: GroupChatSendStatus,
        message: Option<String>,
        roots: Option<&[PathBuf]>,
    ) -> Result<(), DbError> {
        let mut receipts = self.read()?;
        let Some(receipt) = receipts.sends.get_mut(&self.token) else {
            return Ok(());
        };
        // An echo is proof of acceptance even if the agent rejects later.
        // A transport close cannot override any definitive receipt.
        let status = match (receipt.status, status) {
            (Queued, DeliveryUnknown | NotSent) => NotSent,
            (Attempted, DeliveryUnknown | NotSent | Received | Rejected) => status,
            _ => return Ok(()),
        };
        receipt.status = status;
        receipt.message = message.or_else(|| {
            (status == NotSent).then(|| "The connection closed before writing the prompt".into())
        });
        if !matches!(status, NotSent | Rejected) {
            receipts.keep_publication(&self.token);
        } else if let Some(publication) = receipts
            .publication
            .take_if(|write| write.token == self.token)
        {
            let mut previous = publication.previous;
            // Walk past every already-rejected publication without
            // writing any of their bytes back to task.md.
            while receipts
                .superseded_publications
                .last()
                .is_some_and(|write| {
                    receipts
                        .sends
                        .get(&write.token)
                        .is_some_and(|prior| matches!(prior.status, NotSent | Rejected))
                })
            {
                previous = receipts.superseded_publications.pop().unwrap().previous;
            }
            match self.restore_task(publication.digest, previous.as_deref(), roots) {
                Ok(true) => {
                    receipts.publication = receipts.superseded_publications.pop().filter(|write| {
                        receipts
                            .sends
                            .get(&write.token)
                            .is_some_and(|prior| prior.status == Attempted)
                    });
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(room_id = %self.room_id, %error, "Could not restore group chat task");
                    let receipt = receipts.sends.get_mut(&self.token).expect("receipt exists");
                    receipt.message = Some(match receipt.message.take() {
                        Some(message) => format!("{message}. Could not restore task.md: {error}"),
                        None => format!("Could not restore task.md: {error}"),
                    });
                }
            }
            if receipts.publication.is_none() {
                receipts.superseded_publications.clear();
            }
        }
        self.save(&receipts)
    }

    fn restore_task(
        &self,
        digest: [u8; 32],
        previous: Option<&[u8]>,
        roots: Option<&[PathBuf]>,
    ) -> Result<bool, DbError> {
        let room = find_room(&self.dir, &self.room_id)?;
        if room.deleting {
            return Ok(false);
        }
        let wiki = room_wiki_dir(&self.dir, &room, false, roots)?;
        let task = wiki.join(TASK_FILE);
        let _guard = guard_parent(&task)?;
        let Some(current) = read_task(&wiki)? else {
            return Ok(false);
        };
        if <[u8; 32]>::from(Sha256::digest(&current)) != digest {
            return Ok(false);
        }
        if let Some(previous) = previous {
            atomic_write(&task, previous)?;
        } else {
            fs::remove_file(task)?;
        }
        Ok(true)
    }
}

fn sender_prefix(room_id: &str) -> String {
    format!(".sending-{}-", room_key(room_id))
}

fn live_sender_lease(path: &Path) -> Result<bool, DbError> {
    let Some(file) = missing(open_fs_lock(path, false))? else {
        return Ok(false);
    };
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// The caller holds .room. Never wait behind a sender that might need it.
pub(super) fn has_live_sender(dir: &Path, room_id: &str) -> Result<bool, DbError> {
    let prefix = sender_prefix(room_id);
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name
            .to_str()
            .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".lock"))
            && live_sender_lease(&entry.path())?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// An ordinary ACP prompt targeting a room needs the same cross-process
/// sender fence, even when it has no durable structured group receipt.
pub(super) struct RoomSendLease {
    path: PathBuf,
    file: Option<File>,
}

impl RoomSendLease {
    pub(super) async fn acquire(dir: PathBuf, room_id: String) -> Result<Self, AppCommandError> {
        run_blocking(move || {
            let path = dir.join(format!(
                "{}{}.lock",
                sender_prefix(&room_id),
                Uuid::new_v4()
            ));
            let file = open_lock_file(&path)?;
            file.try_lock().map_err(io::Error::from)?;
            Ok(Self {
                path,
                file: Some(file),
            })
        })
        .await
    }
}

impl Drop for RoomSendLease {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = fs::remove_file(&self.path);
    }
}

fn validate_mention_member_ids(
    room: &GroupChatRoom,
    ids: Option<&[String]>,
) -> Result<(), AppCommandError> {
    if ids.is_some_and(|ids| {
        ids.iter()
            .any(|id| !room.members.iter().any(|member| &member.id == id))
    }) {
        return Err(AppCommandError::invalid_input(
            "A selected group member no longer belongs to this room",
        )
        .with_i18n(MENTION_MEMBERS_REMOVED_KEY, Default::default()));
    }
    Ok(())
}

impl GroupChatPrompt {
    /// A repeated send returns the original admission without enqueuing twice,
    /// including after the client reconnects to a different ACP connection.
    pub(crate) async fn register(
        conn: &DatabaseConnection,
        source: GroupChatPromptSource,
        token: String,
        conversation_id: i32,
        connection_id: String,
        working_dir: Option<PathBuf>,
        connection_rev: Option<i64>,
    ) -> Result<Option<Arc<Self>>, AppCommandError> {
        if render_operation_frame(&token).is_none() {
            return Err(AppCommandError::invalid_input(
                "Invalid group chat message token",
            ));
        }
        let GroupChatPromptSource {
            data_dir,
            context,
            web,
        } = source;
        let path = data_dir.clone();
        let id = context.room_id.clone();
        let dir = run_blocking(move || existing_rooms_dir(&path, &id)).await?;
        let op = Operation {
            dir,
            room_id: context.room_id,
            token,
        };
        let lock = op.lock().await?;
        let room =
            binding::recover_under_lock(conn, &op.dir, read_room(&op.dir, &op.room_id).await?)
                .await?;
        binding::check_binding_rev(&room, context.expected_binding_rev)?;
        if let Some(rev) = connection_rev {
            binding::check_binding_rev(&room, rev)?;
        }
        if room.conversation_id == Some(conversation_id) {
            let row = verify_live_binding(conn, &room.id, conversation_id, false).await?;
            if let Some(cwd) = &working_dir {
                admission::check_working_dir(conn, &room, row.folder_id, cwd).await?;
            }
        }
        let db = conn.clone();
        run_blocking(move || {
            let _lock = lock;
            let mut receipts = op.read()?;
            if let Some(existing) = receipts.sends.get(&op.token) {
                if existing.conversation_id != conversation_id {
                    return Err(DbError::Validation(
                        "Group chat token belongs to a different conversation".into(),
                    ));
                }
                return Ok(Ok(None));
            }
            // Existing tokens report their recorded admission. Check member
            // IDs for new sends before creating a lease or writing a receipt.
            if let Err(error) =
                validate_mention_member_ids(&room, context.mention_member_ids.as_deref())
            {
                return Ok(Err(error));
            }
            let rejection = if room.conversation_id != Some(conversation_id) {
                Some("Group chat prompt does not match the room's bound conversation")
            } else if context.task_content.trim().is_empty() {
                Some("Group chat task is empty")
            } else {
                None
            };
            // Hold a per-operation OS lease until the connection drops its
            // last receipt. It disappears on process exit even if Drop cannot
            // record a final status, including on a separately hosted Web UI.
            let lease = if rejection.is_none() {
                let lease = open_lock_file(&op.lease_file())?;
                match lease.try_lock() {
                    Ok(()) => {}
                    Err(std::fs::TryLockError::WouldBlock) => {
                        return Err(DbError::Conflict("Group chat send token is in use".into()));
                    }
                    Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
                }
                Some(lease)
            } else {
                None
            };
            receipts.sends.insert(
                op.token.clone(),
                GroupChatSendReceipt {
                    conversation_id,
                    connection_id,
                    status: if rejection.is_some() { NotSent } else { Queued },
                    message: rejection.map(str::to_owned),
                },
            );
            if let Err(error) = op.save(&receipts) {
                drop(lease);
                let _ = fs::remove_file(op.lease_file());
                return Err(error);
            }
            if let Some(reason) = rejection {
                return Err(DbError::Validation(reason.into()));
            }
            Ok(Ok(Some(Arc::new(Self {
                operation: op,
                conversation_id,
                db,
                data_dir,
                web,
                binding_rev: room.binding_rev,
                working_dir,
                task_content: context.task_content,
                mention_member_ids: context.mention_member_ids,
                lease,
            }))))
        })
        .await?
    }

    pub(crate) fn receipt(self: &Arc<Self>) -> PromptReceipt {
        PromptReceipt {
            op_id: self.operation.token.clone(),
            sink: self.clone(),
            room_source: Some(super::room_run::RoomRunSource {
                conn: self.db.clone(),
                data_dir: self.data_dir.clone(),
                room_id: self.operation.room_id.clone(),
            }),
            room_run: None,
        }
    }

    pub(crate) async fn not_sent(&self, message: String) {
        self.resolve(NotSent, Some(message)).await;
    }

    async fn resolve(&self, status: GroupChatSendStatus, message: Option<String>) {
        let op = self.operation.clone();
        // If workspace access changed after dispatch, do not overwrite its
        // task file while settling the receipt. An empty allowlist still
        // permits Codeg's own data directory.
        let roots = if matches!(status, NotSent | Rejected) {
            match self.workspace_roots().await {
                Ok(roots) => roots,
                Err(error) => {
                    tracing::warn!(room_id = %op.room_id, error = %error.message, "Unable to refresh group chat workspace access");
                    Some(Vec::new())
                }
            }
        } else {
            None
        };
        let result = async {
            let lock = op.lock().await?;
            run_blocking(move || {
                let _lock = lock;
                op.resolve_locked(status, message, roots.as_deref())
            })
            .await
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(room_id = %self.operation.room_id, %error, "Could not record group chat receipt");
        }
    }

    async fn workspace_roots(&self) -> Result<Option<Vec<PathBuf>>, AppCommandError> {
        if self.web {
            Ok(Some(registered_workspace_paths(&self.db).await?))
        } else {
            Ok(None)
        }
    }
}

#[async_trait::async_trait]
impl PromptReceiptSink for GroupChatPrompt {
    fn holds_room_send_lease(&self) -> bool {
        true
    }

    async fn attempted(&self, op_id: &str) -> Result<(), String> {
        debug_assert_eq!(self.operation.token, op_id);
        let op = self.operation.clone();
        let conversation_id = self.conversation_id;
        let roots = match self.workspace_roots().await {
            Ok(roots) => roots,
            Err(error) => {
                let message = error.detail.unwrap_or(error.message);
                self.not_sent(message.clone()).await;
                return Err(message);
            }
        };
        let content = task_markdown(&self.task_content);
        let result = async {
            let lock = op.lock().await?;
            let room = binding::recover_under_lock(
                &self.db,
                &op.dir,
                read_room(&op.dir, &op.room_id).await?,
            )
            .await?;
            binding::check_binding_rev(&room, self.binding_rev)?;
            if room.conversation_id != Some(conversation_id) {
                return Err(command_error(DbError::GroupChatSessionChanged));
            }
            validate_mention_member_ids(&room, self.mention_member_ids.as_deref())?;
            let row = verify_live_binding(&self.db, &room.id, conversation_id, false).await?;
            if let Some(cwd) = &self.working_dir {
                admission::check_working_dir(&self.db, &room, row.folder_id, cwd).await?;
            }
            run_blocking(move || {
                let _lock = lock;
                let mut receipts = op.read()?;
                let receipt = receipts.sends.get_mut(&op.token).ok_or_else(|| {
                    DbError::Validation("Group chat prompt has no admission receipt".into())
                })?;
                if receipt.status != Queued {
                    return Err(DbError::Validation(
                        "Group chat prompt was already handled".into(),
                    ));
                }
                let wiki = initialize_wiki(&op.dir, &room, roots.as_deref())?;
                ensure_wiki_file(&wiki, INDEX_FILE, INITIAL_INDEX)?;
                let task = wiki.join(TASK_FILE);
                let _guard = guard_parent(&task)?;
                let previous = read_task(&wiki)?;
                let previous_digest = previous
                    .as_ref()
                    .map(|bytes| <[u8; 32]>::from(Sha256::digest(bytes)));
                // Stage the entire replacement first. If we lose the runtime after
                // recording the attempt, the same token still cannot dispatch again.
                let staged = staged_file(&task, content.as_bytes())?;
                ensure_regular_file_or_missing(&task)?;
                receipt.status = Attempted;
                let mut previous_publication = receipts.publication.replace(Publication {
                    token: op.token.clone(),
                    digest: Sha256::digest(content.as_bytes()).into(),
                    previous,
                });
                // Continue the chain only when the snapshot actually belongs to
                // that publication. A manual edit starts a new baseline.
                let detached = if previous_publication
                    .as_ref()
                    .is_some_and(|write| Some(write.digest) == previous_digest)
                {
                    receipts
                        .superseded_publications
                        .push(previous_publication.take().expect("matching publication"));
                    None
                } else {
                    Some(std::mem::take(&mut receipts.superseded_publications))
                };
                op.save(&receipts)?;
                if let Err(error) = publish_staged_file(staged, &task) {
                    // The original task file is still in place. Restore the prior
                    // token's ownership so its late rejection can still reconcile.
                    let message = format!("Could not publish task.md: {error}");
                    receipts.publication = match detached {
                        Some(chain) => {
                            receipts.superseded_publications = chain;
                            previous_publication
                        }
                        None => receipts.superseded_publications.pop(),
                    };
                    if let Some(receipt) = receipts.sends.get_mut(&op.token) {
                        receipt.status = NotSent;
                        receipt.message = Some(message);
                    }
                    op.save(&receipts)?;
                    return Err(error);
                }
                Ok(())
            })
            .await
        }
        .await;
        if let Err(error) = result {
            let message = error.detail.unwrap_or(error.message);
            self.not_sent(message.clone()).await;
            return Err(message);
        }
        Ok(())
    }

    async fn received(&self, op_id: &str, via: ReceiptVia) {
        debug_assert_eq!(self.operation.token, op_id);
        let status = if via == ReceiptVia::PromptRejected {
            Rejected
        } else {
            Received
        };
        self.resolve(status, None).await;
    }

    async fn not_sent(&self, op_id: &str, reason: &str) {
        debug_assert_eq!(self.operation.token, op_id);
        GroupChatPrompt::not_sent(self, reason.to_owned()).await;
    }
}

impl Drop for GroupChatPrompt {
    fn drop(&mut self) {
        // Last handle: the command was dropped before dispatch, or its
        // connection ended. Keep the task file whenever delivery is uncertain.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let op = self.operation.clone();
        let lease = self.lease.take();
        runtime.spawn(async move {
            let room_id = op.room_id.clone();
            let result = async {
                let lock = op.lock().await?;
                run_blocking(move || {
                    let _lock = lock;
                    let result = op.resolve_locked(DeliveryUnknown, None, None);
                    drop(lease);
                    let _ = fs::remove_file(op.lease_file());
                    result
                })
                .await
            }
            .await;
            if let Err(error) = result {
                tracing::warn!(%room_id, %error, "Could not close group chat receipt");
            }
        });
    }
}

fn read_task(wiki: &Path) -> Result<Option<Vec<u8>>, DbError> {
    missing(open_checked_file(wiki, Path::new(TASK_FILE)))?
        .map(|(_, mut file)| {
            let mut previous = Vec::new();
            file.read_to_end(&mut previous)?;
            Ok(previous)
        })
        .transpose()
}

pub(crate) async fn group_chat_send_receipt(
    data_dir: PathBuf,
    room_id: String,
    client_message_id: String,
) -> Result<Option<GroupChatSendReceipt>, AppCommandError> {
    let Some(dir) = run_blocking(move || missing(rooms_dir(&data_dir, false))).await? else {
        return Ok(None);
    };
    let op = Operation {
        dir,
        room_id,
        token: client_message_id,
    };
    let lock = match op.lock().await {
        Err(error) if matches!(error.code, AppErrorCode::NotFound) => return Ok(None),
        result => result?,
    };
    run_blocking(move || {
        let _lock = lock;
        let mut receipts = op.read()?;
        let Some(receipt) = receipts.sends.get_mut(&op.token) else {
            return Ok(None);
        };
        if matches!(receipt.status, Queued | Attempted) && !op.has_live_sender()? {
            if receipt.status == Queued {
                receipt.status = NotSent;
                receipt.message = Some("The connection closed before writing the prompt".into());
            } else {
                receipt.status = DeliveryUnknown;
            }
            let receipt = receipt.clone();
            receipts.keep_publication(&op.token);
            op.save(&receipts)?;
            let _ = fs::remove_file(op.lease_file());
            return Ok(Some(receipt));
        }
        Ok(Some(receipt.clone()))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{test_helpers, AppDatabase};

    struct Fixture {
        _temp: tempfile::TempDir,
        db: AppDatabase,
        data_dir: PathBuf,
        room: GroupChatRoom,
        task: PathBuf,
        cid: i32,
    }

    impl Fixture {
        async fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let db = test_helpers::fresh_in_memory_db().await;
            let data_dir = temp.path().to_owned();
            let room = test_prompt_room(&data_dir, None, None);
            let binding = ensure_group_chat_binding(
                db.conn.clone(),
                EventEmitter::Noop,
                data_dir.clone(),
                room.id.clone(),
            )
            .await
            .unwrap();
            let task = Path::new(&room.collab_dir).join(TASK_FILE);
            Self {
                _temp: temp,
                db,
                data_dir,
                room,
                task,
                cid: binding.conversation_id,
            }
        }

        async fn register(
            &self,
            token: &str,
            conn_id: &str,
            task: &str,
        ) -> Option<Arc<GroupChatPrompt>> {
            GroupChatPrompt::register(
                &self.db.conn,
                GroupChatPromptSource {
                    data_dir: self.data_dir.clone(),
                    web: false,
                    context: GroupChatPromptContext {
                        room_id: self.room.id.clone(),
                        task_content: task.into(),
                        expected_binding_rev: 0,
                        mention_member_ids: None,
                    },
                },
                token.into(),
                self.cid,
                conn_id.into(),
                None,
                None,
            )
            .await
            .unwrap()
        }

        async fn receipt(&self, token: &str) -> GroupChatSendReceipt {
            group_chat_send_receipt(self.data_dir.clone(), self.room.id.clone(), token.into())
                .await
                .unwrap()
                .unwrap()
        }

        fn task(&self) -> String {
            fs::read_to_string(&self.task).unwrap()
        }
    }

    #[tokio::test]
    async fn group_chat_register_validates_member_ids_against_the_current_roster() {
        let f = Fixture::new().await;
        let first = &f.room.members[0];
        let mut same_name = f.room.members[1].clone();
        same_name.name = first.name.clone();
        let update = |members| UpdateGroupChatRoomRequest {
            members: Some(members),
            ..Default::default()
        };
        update_room(
            &f.data_dir,
            &f.room.id,
            update(vec![first.clone(), same_name.clone()]),
        )
        .await
        .unwrap();

        let register = |token: &'static str, member_ids: Vec<String>, web| {
            GroupChatPrompt::register(
                &f.db.conn,
                GroupChatPromptSource {
                    data_dir: f.data_dir.clone(),
                    web,
                    context: serde_json::from_value(serde_json::json!({
                        "roomId": f.room.id,
                        "taskContent": format!("@{} inspect the draft", first.name),
                        "mentionMemberIds": member_ids,
                    }))
                    .unwrap(),
                },
                token.into(),
                f.cid,
                "conn".into(),
                None,
                None,
            )
        };

        let admitted = register("valid-mention", vec![first.id.clone()], false)
            .await
            .unwrap()
            .expect("a current member ID should be admitted");
        update_room(&f.data_dir, &f.room.id, update(vec![same_name.clone()]))
            .await
            .unwrap();

        assert!(register("valid-mention", vec![first.id.clone()], false)
            .await
            .unwrap()
            .is_none());
        assert_eq!(f.receipt("valid-mention").await.status, Queued);
        let reason = admitted.receipt().attempted().await.unwrap_err();
        assert!(reason.contains("no longer belongs to this room"));
        let failed = f.receipt("valid-mention").await;
        assert_eq!(failed.status, NotSent);
        assert_eq!(failed.message.as_deref(), Some(reason.as_str()));
        assert_eq!(f.task(), INITIAL_TASK);
        drop(admitted);

        for (token, id, web) in [
            ("removed-mention", first.id.clone(), true),
            ("unknown-mention", "missing-member".to_owned(), false),
        ] {
            let error = register(token, vec![same_name.id.clone(), id], web)
                .await
                .err()
                .expect("stale member IDs must reject the whole send");
            assert!(matches!(error.code, AppErrorCode::InvalidInput));
            assert!(group_chat_send_receipt(f.data_dir.clone(), f.room.id.clone(), token.into())
                .await
                .unwrap()
                .is_none());
        }
    }

    #[tokio::test]
    async fn group_chat_receipt_refuses_a_task_write_error_after_enqueue() {
        let f = Fixture::new().await;
        let prompt = f
            .register("group-write-failed", "conn1", "new")
            .await
            .unwrap()
            .receipt();
        assert_eq!(f.receipt("group-write-failed").await.status, Queued);
        assert_eq!(f.task(), INITIAL_TASK);
        fs::remove_file(&f.task).unwrap();
        fs::create_dir(&f.task).unwrap();
        assert!(prompt.attempted().await.is_err());
        let failed = f.receipt("group-write-failed").await;
        assert_eq!(failed.status, NotSent);
        assert!(failed.message.is_some());
        assert!(f.task.is_dir());
    }

    #[tokio::test]
    async fn group_chat_receipt_restores_task_only_for_its_token_and_digest() {
        let f = Fixture::new().await;
        fs::write(&f.task, "initial bytes").unwrap();
        let first = f
            .register("old-1", "conn1", "first")
            .await
            .unwrap()
            .receipt();
        first.attempted().await.unwrap();
        assert!(f.task().ends_with("first"));
        first.received(ReceiptVia::PromptRejected).await;
        assert_eq!(f.task(), "initial bytes");
        assert_eq!(f.receipt("old-1").await.status, Rejected);

        let old = f
            .register("old-2", "conn1", "older round")
            .await
            .unwrap()
            .receipt();
        old.attempted().await.unwrap();
        let new = f
            .register("new-2", "conn2", "new round")
            .await
            .unwrap()
            .receipt();
        new.attempted().await.unwrap();
        let latest = f.task();
        old.received(ReceiptVia::PromptRejected).await;
        assert_eq!(f.task(), latest);
        fs::write(&f.task, "manual edit").unwrap();
        new.received(ReceiptVia::PromptRejected).await;
        assert_eq!(f.task(), "manual edit");
        assert_eq!(f.receipt("old-2").await.status, Rejected);
        assert_eq!(f.receipt("new-2").await.status, Rejected);

        let echoed = f
            .register("echoed", "conn2", "confirmed")
            .await
            .unwrap()
            .receipt();
        echoed.attempted().await.unwrap();
        echoed.received(ReceiptVia::UserMessageEcho).await;
        echoed.received(ReceiptVia::PromptRejected).await;
        assert!(f.task().ends_with("confirmed"));
        assert_eq!(f.receipt("echoed").await.status, Received);
    }

    async fn overlapping_task_rejections(newer_first: bool) {
        let f = Fixture::new().await;
        let original = b"original task\r\nwith trailing spaces  \r\n";
        fs::write(&f.task, original).unwrap();
        let a = f.register("a", "conn1", "first").await.unwrap().receipt();
        a.attempted().await.unwrap();
        let first = f.task();
        let b = f.register("b", "conn2", "second").await.unwrap().receipt();
        b.attempted().await.unwrap();
        let second = f.task();

        if newer_first {
            b.received(ReceiptVia::PromptRejected).await;
            assert_eq!(f.task(), first);
            a.received(ReceiptVia::PromptRejected).await;
        } else {
            a.received(ReceiptVia::PromptRejected).await;
            assert_eq!(f.task(), second);
            b.received(ReceiptVia::PromptRejected).await;
        }

        assert_eq!(f.receipt("a").await.status, Rejected);
        assert_eq!(f.receipt("b").await.status, Rejected);
        assert_eq!(fs::read(&f.task).unwrap(), original);
    }

    #[tokio::test]
    async fn group_chat_receipt_rolls_back_newer_then_older_rejection() {
        overlapping_task_rejections(true).await;
    }

    #[tokio::test]
    async fn group_chat_receipt_rolls_back_older_then_newer_rejection() {
        overlapping_task_rejections(false).await;
    }

    #[tokio::test]
    async fn group_chat_receipt_keeps_confirmed_task_after_overlapping_rejection() {
        for newer_confirmed in [true, false] {
            let f = Fixture::new().await;
            let a = f.register("a", "conn1", "first").await.unwrap().receipt();
            a.attempted().await.unwrap();
            let first = f.task();
            let b = f.register("b", "conn2", "second").await.unwrap().receipt();
            b.attempted().await.unwrap();
            let second = f.task();

            if newer_confirmed {
                b.received(ReceiptVia::UserMessageEcho).await;
                a.received(ReceiptVia::PromptRejected).await;
                assert_eq!(f.task(), second);
            } else {
                a.received(ReceiptVia::UserMessageEcho).await;
                b.received(ReceiptVia::PromptRejected).await;
                assert_eq!(f.task(), first);
            }
        }
    }

    #[tokio::test]
    async fn group_chat_receipt_disconnect_is_queryable_and_the_same_token_never_retries() {
        let f = Fixture::new().await;
        let (a, b) = tokio::join!(
            f.register("the-same-token", "expected", "initial"),
            f.register("the-same-token", "expected", "initial"),
        );
        let prompt = match (a, b) {
            (Some(prompt), None) | (None, Some(prompt)) => prompt.receipt(),
            _ => panic!("the token must be admitted exactly once"),
        };
        prompt.attempted().await.unwrap();
        assert_eq!(f.receipt("the-same-token").await.status, Attempted);
        drop(prompt);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if f.receipt("the-same-token").await.status == DeliveryUnknown {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(f.task().ends_with("initial"));
        assert!(f
            .register("the-same-token", "replacement", "duplicate")
            .await
            .is_none());
        assert_eq!(f.receipt("the-same-token").await.connection_id, "expected");
        assert!(f.task().ends_with("initial"));
    }

    #[tokio::test]
    async fn group_chat_receipt_reconciles_an_abandoned_sender_after_restart() {
        let f = Fixture::new().await;
        let queued = f
            .register("abandoned-before-send", "conn1", "never written")
            .await
            .unwrap();
        let mut queued = Arc::try_unwrap(queued).ok().unwrap();
        // Closing the OS lease without running Drop models a process exit.
        drop(queued.lease.take());
        assert_eq!(f.receipt("abandoned-before-send").await.status, NotSent);
        assert_eq!(f.task(), INITIAL_TASK);

        let attempted = f
            .register("abandoned-after-attempt", "conn1", "possibly sent")
            .await
            .unwrap();
        attempted
            .attempted("abandoned-after-attempt")
            .await
            .unwrap();
        let mut attempted = Arc::try_unwrap(attempted).ok().unwrap();
        drop(attempted.lease.take());
        assert_eq!(
            f.receipt("abandoned-after-attempt").await.status,
            DeliveryUnknown
        );
        assert!(f.task().ends_with("possibly sent"));
        assert!(f
            .register("abandoned-after-attempt", "conn2", "duplicate")
            .await
            .is_none());
    }
}
