//! Compatibility receipts for the ordinary ACP prompt entry point.

use std::{collections::BTreeMap, sync::Arc};

use serde::{Deserialize, Serialize};

use super::*;
use crate::{
    acp::{
        agent_mentions::render_operation_frame,
        execution_identity::ExecutionIdentity,
        prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia},
    },
    db::{
        entities::{
            group_chat_message as room_messages, room_delivery_receipt as deliveries,
            room_member_session as sessions,
        },
        service::app_metadata_service::{get_value_conn, upsert_value},
    },
    models::group_chat::{
        GroupChatPromptContext, GroupChatSendReceipt, GroupChatSendStatus,
        MENTION_MEMBERS_REMOVED_KEY,
    },
};

use GroupChatSendStatus::{Attempted, DeliveryUnknown, NotSent, Queued, Received, Rejected};

pub struct GroupChatPromptSource {
    pub data_dir: PathBuf,
    pub context: GroupChatPromptContext,
    pub web: bool,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct RoomReceipts {
    sends: BTreeMap<String, GroupChatSendReceipt>,
    publication: Option<Publication>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    superseded_publications: Vec<Publication>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    owners: BTreeMap<String, ExecutionIdentity>,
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
            self.superseded_publications.drain(..=index);
        }
    }

    fn finish(
        &mut self,
        token: &str,
        status: GroupChatSendStatus,
        message: Option<String>,
    ) -> Option<Publication> {
        let receipt = self.sends.get_mut(token)?;
        let status = match (receipt.status, status) {
            (Queued, DeliveryUnknown | NotSent) => NotSent,
            (Attempted, DeliveryUnknown | NotSent | Received | Rejected) => status,
            _ => return None,
        };
        receipt.status = status;
        receipt.message = message.or_else(|| {
            (status == NotSent).then(|| "The connection closed before writing the prompt".into())
        });
        self.owners.remove(token);
        if !matches!(status, NotSent | Rejected) {
            self.keep_publication(token);
            return None;
        }
        let mut publication = self.publication.take_if(|write| write.token == token)?;
        while self.superseded_publications.last().is_some_and(|write| {
            self.sends
                .get(&write.token)
                .is_some_and(|prior| matches!(prior.status, NotSent | Rejected))
        }) {
            publication.previous = self
                .superseded_publications
                .pop()
                .and_then(|write| write.previous);
        }
        self.publication = self.superseded_publications.pop().filter(|write| {
            self.sends
                .get(&write.token)
                .is_some_and(|prior| prior.status == Attempted)
        });
        if self.publication.is_none() {
            self.superseded_publications.clear();
        }
        Some(publication)
    }
}

#[derive(Serialize, Deserialize)]
struct Publication {
    token: String,
    digest: [u8; 32],
    previous: Option<Vec<u8>>,
}

fn receipt_key(room_id: &str) -> String {
    format!("group_chat.compat_receipt.{}", room_key(room_id))
}

pub(super) fn read_legacy_sends(dir: &Path, room_id: &str) -> Result<RoomReceipts, DbError> {
    let name = PathBuf::from(format!(".send-{}.json", room_key(room_id)));
    match missing(open_checked_file(dir, &name))? {
        Some((_, file)) => Ok(serde_json::from_reader(file).map_err(io::Error::from)?),
        None => Ok(RoomReceipts::default()),
    }
}

pub(super) async fn import_legacy_sends(
    tx: &impl ConnectionTrait,
    room_id: &str,
    mut receipts: RoomReceipts,
) -> Result<(), DbError> {
    if receipts.sends.is_empty() {
        return Ok(());
    }
    let tokens = receipts.sends.keys().cloned().collect::<Vec<_>>();
    for token in tokens {
        receipts.finish(&token, DeliveryUnknown, None);
    }
    receipts.publication = None;
    receipts.superseded_publications.clear();
    receipts.owners.clear();
    write_receipts(tx, room_id, &receipts).await
}

async fn read_receipts(
    conn: &impl ConnectionTrait,
    room_id: &str,
) -> Result<RoomReceipts, DbError> {
    get_value_conn(conn, &receipt_key(room_id))
        .await?
        .map_or(Ok(RoomReceipts::default()), |raw| {
            serde_json::from_str(&raw).map_err(|error| DbError::Migration(error.to_string()))
        })
}

pub(super) async fn compatibility_receipt(
    conn: &impl ConnectionTrait,
    room_id: &str,
    token: &str,
) -> Result<Option<GroupChatSendReceipt>, DbError> {
    Ok(read_receipts(conn, room_id).await?.sends.remove(token))
}

async fn timeline_user_message(
    conn: &impl ConnectionTrait,
    room_id: &str,
    token: &str,
) -> Result<Option<room_messages::Model>, DbError> {
    Ok(room_messages::Entity::find()
        .filter(room_messages::Column::RoomId.eq(room_id))
        .filter(
            room_messages::Column::IdempotencyKey
                .eq(serde_json::json!(["user", token]).to_string()),
        )
        .one(conn)
        .await?)
}

async fn write_receipts(
    conn: &impl ConnectionTrait,
    room_id: &str,
    receipts: &RoomReceipts,
) -> Result<(), DbError> {
    let encoded =
        serde_json::to_string(receipts).map_err(|error| DbError::Migration(error.to_string()))?;
    upsert_value(conn, &receipt_key(room_id), &encoded).await
}

pub(super) async fn cancel_compat_sends(
    conn: &impl ConnectionTrait,
    room_id: &str,
) -> Result<(), DbError> {
    let mut receipts = read_receipts(conn, room_id).await?;
    if receipts.owners.is_empty() {
        return Ok(());
    }
    let tokens = receipts.owners.keys().cloned().collect::<Vec<_>>();
    for token in tokens {
        receipts.finish(&token, DeliveryUnknown, None);
    }
    write_receipts(conn, room_id, &receipts).await
}

pub(super) async fn compat_send_in_use(
    conn: &impl ConnectionTrait,
    room_id: &str,
) -> Result<bool, DbError> {
    Ok(!read_receipts(conn, room_id).await?.owners.is_empty())
}

pub(super) async fn reconcile_compat_sends(
    conn: &DatabaseConnection,
    room_id: &str,
) -> Result<(), AppCommandError> {
    let mut abandoned = Vec::new();
    for (token, owner) in read_receipts(conn, room_id).await?.owners {
        if owner.reconcile_release().await? {
            abandoned.push(token);
        }
    }
    if !abandoned.is_empty() {
        let tx = authority::writer(conn).await?;
        let mut receipts = read_receipts(&tx, room_id).await?;
        for token in abandoned {
            receipts.finish(&token, DeliveryUnknown, None);
        }
        write_receipts(&tx, room_id, &receipts).await?;
        tx.commit().await.map_err(DbError::from)?;
    }
    Ok(())
}

pub struct GroupChatPrompt {
    db: DatabaseConnection,
    data_dir: PathBuf,
    room_id: String,
    token: String,
    conversation_id: i32,
    binding_rev: i64,
    working_dir: Option<PathBuf>,
    task_content: String,
    mention_member_ids: Option<Vec<String>>,
    web: bool,
    _activity: authority::RoomReservation,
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
    pub async fn register(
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
        authority::ensure(conn, &data_dir).await?;
        let room = authority::active_room(conn, &context.room_id).await?;
        if web {
            binding::authorize_web_room(conn, &data_dir, &room).await?;
        }
        if room.conversation_id == Some(conversation_id) {
            let row = verify_live_binding(conn, &room.id, conversation_id, true).await?;
            if let Some(cwd) = &working_dir {
                admission::check_working_dir(conn, &room, row.folder_id, cwd).await?;
            }
        }
        let owner = ExecutionIdentity::capture(std::process::id())?
            .ok_or_else(|| AppCommandError::io_error("Could not identify the host process"))?;
        let tx = authority::writer(conn).await?;
        let room = authority::active_room(&tx, &context.room_id).await?;
        binding::check_binding_rev(&room, context.expected_binding_rev)?;
        if let Some(rev) = connection_rev {
            binding::check_binding_rev(&room, rev)?;
        }
        let mut receipts = read_receipts(&tx, &room.id).await?;
        if let Some(existing) = receipts.sends.get(&token) {
            if existing.conversation_id != conversation_id {
                return Err(AppCommandError::invalid_input(
                    "Group chat token belongs to a different conversation",
                ));
            }
            return Ok(None);
        }
        admission::require_compatibility_mode(&room)?;
        if timeline_user_message(&tx, &room.id, &token).await?.is_some() {
            return Ok(None);
        }
        validate_mention_member_ids(&room, context.mention_member_ids.as_deref())?;
        let rejection = if room.conversation_id != Some(conversation_id) {
            Some("Group chat prompt does not match the room's bound conversation")
        } else if context.task_content.trim().is_empty() {
            Some("Group chat task is empty")
        } else {
            None
        };
        receipts.sends.insert(
            token.clone(),
            GroupChatSendReceipt {
                conversation_id,
                connection_id,
                status: if rejection.is_some() { NotSent } else { Queued },
                message: rejection.map(str::to_owned),
            },
        );
        if let Some(reason) = rejection {
            write_receipts(&tx, &room.id, &receipts).await?;
            tx.commit().await.map_err(DbError::from)?;
            return Err(AppCommandError::invalid_input(reason));
        }
        receipts.owners.insert(token.clone(), owner);
        write_receipts(&tx, &room.id, &receipts).await?;
        let activity = authority::reserve_activity(conn, &tx, &room, owner).await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok(Some(Arc::new(Self {
            db: conn.clone(),
            data_dir,
            room_id: room.id,
            token,
            conversation_id,
            binding_rev: room.binding_rev,
            working_dir,
            task_content: context.task_content,
            mention_member_ids: context.mention_member_ids,
            web,
            _activity: activity,
        })))
    }

    pub fn receipt(self: &Arc<Self>) -> PromptReceipt {
        PromptReceipt {
            op_id: self.token.clone(),
            sink: self.clone(),
            room_source: Some(super::room_run::RoomRunSource {
                conn: self.db.clone(),
                data_dir: self.data_dir.clone(),
                room_id: self.room_id.clone(),
            }),
            room_run: None,
        }
    }

    pub async fn not_sent(&self, message: String) {
        self.resolve(NotSent, Some(message)).await;
    }

    async fn workspace_roots(&self) -> Result<Option<Vec<PathBuf>>, AppCommandError> {
        if self.web {
            Ok(Some(registered_workspace_paths(&self.db).await?))
        } else {
            Ok(None)
        }
    }

    async fn resolve(&self, status: GroupChatSendStatus, message: Option<String>) {
        let result = async {
            // Only definitive failures can undo a publication, while a matching
            // digest guards manual or later updates to the Wiki.
            let reservation = if matches!(status, NotSent | Rejected) {
                authority::reserve_wiki(&self.db, &self.data_dir, &self.room_id)
                    .await
                    .ok()
            } else {
                None
            };
            let tx = authority::writer(&self.db).await?;
            let mut receipts = read_receipts(&tx, &self.room_id).await?;
            let rollback = receipts.finish(&self.token, status, message);
            write_receipts(&tx, &self.room_id, &receipts).await?;
            tx.commit().await.map_err(DbError::from)?;
            if let (Some(reservation), Some(rollback)) = (&reservation, rollback) {
                if reservation.room.binding_rev == self.binding_rev {
                    let roots = self.workspace_roots().await?;
                    let data_dir = self.data_dir.clone();
                    let room = reservation.room.clone();
                    run_blocking(move || {
                        restore_task(&data_dir, &room, rollback, roots.as_deref())
                    })
                    .await?;
                }
            }
            if let Some(reservation) = reservation {
                reservation.release().await?;
            }
            Ok::<_, AppCommandError>(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(target: "codeg_lib::group_chat::send", room_id = %self.room_id, %error, "Could not settle group chat compatibility receipt");
        }
    }

    async fn publish_attempt(&self) -> Result<(), AppCommandError> {
        let roots = self.workspace_roots().await?;
        let reservation = authority::reserve_wiki(&self.db, &self.data_dir, &self.room_id).await?;
        let room = &reservation.room;
        binding::check_binding_rev(room, self.binding_rev)?;
        validate_mention_member_ids(room, self.mention_member_ids.as_deref())?;
        let row = verify_live_binding(&self.db, &room.id, self.conversation_id, true).await?;
        if room.conversation_id != Some(row.id) {
            return Err(command_error(DbError::GroupChatSessionChanged));
        }
        if let Some(cwd) = &self.working_dir {
            admission::check_working_dir(&self.db, room, row.folder_id, cwd).await?;
        }
        let room = room.clone();
        let data_dir = self.data_dir.clone();
        let content = task_markdown(&self.task_content);
        let digest = Sha256::digest(content.as_bytes()).into();
        let (staged, task, previous) = run_blocking(move || {
            let dir = rooms_dir(&data_dir, false)?;
            let wiki = initialize_wiki(&dir, &room, roots.as_deref())?;
            ensure_wiki_file(&wiki, INDEX_FILE, INITIAL_INDEX)?;
            let task = wiki.join(TASK_FILE);
            let previous = read_task(&wiki)?;
            let staged = staged_file(&task, content.as_bytes())?;
            Ok((staged, task, previous))
        })
        .await?;
        let tx = authority::writer(&self.db).await?;
        let room = authority::active_room(&tx, &self.room_id).await?;
        admission::require_compatibility_mode(&room)?;
        binding::check_binding_rev(&room, self.binding_rev)?;
        validate_mention_member_ids(&room, self.mention_member_ids.as_deref())?;
        if room.conversation_id != Some(self.conversation_id) {
            return Err(command_error(DbError::GroupChatSessionChanged));
        }
        let mut receipts = read_receipts(&tx, &self.room_id).await?;
        let receipt = receipts
            .sends
            .get_mut(&self.token)
            .filter(|receipt| receipt.status == Queued)
            .ok_or_else(|| {
                AppCommandError::invalid_input("Group chat prompt was already handled")
            })?;
        receipt.status = Attempted;
        let previous_digest = previous
            .as_ref()
            .map(|bytes| <[u8; 32]>::from(Sha256::digest(bytes)));
        if let Some(old) = receipts.publication.replace(Publication {
            token: self.token.clone(),
            digest,
            previous,
        }) {
            if Some(old.digest) == previous_digest {
                receipts.superseded_publications.push(old);
            } else {
                receipts.superseded_publications.clear();
            }
        }
        write_receipts(&tx, &self.room_id, &receipts).await?;
        tx.commit().await.map_err(DbError::from)?;
        run_blocking(move || {
            let _guard = guard_parent(&task)?;
            publish_staged_file(staged, &task)
        })
        .await?;
        reservation.release().await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl PromptReceiptSink for GroupChatPrompt {
    fn holds_room_send_lease(&self) -> bool {
        true
    }

    async fn attempted(&self, op_id: &str) -> Result<(), String> {
        debug_assert_eq!(op_id, self.token);
        if let Err(error) = self.publish_attempt().await {
            let message = error.detail.unwrap_or(error.message);
            self.not_sent(message.clone()).await;
            return Err(message);
        }
        Ok(())
    }

    async fn received(&self, op_id: &str, via: ReceiptVia) {
        debug_assert_eq!(op_id, self.token);
        let status = if via == ReceiptVia::PromptRejected {
            Rejected
        } else {
            Received
        };
        self.resolve(status, None).await;
    }

    async fn not_sent(&self, op_id: &str, reason: &str) {
        debug_assert_eq!(op_id, self.token);
        GroupChatPrompt::not_sent(self, reason.to_owned()).await;
    }
}

impl Drop for GroupChatPrompt {
    fn drop(&mut self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let conn = self.db.clone();
        let token = self.token.clone();
        let room_id = self.room_id.clone();
        runtime.spawn(async move {
            let result = async {
                let tx = authority::writer(&conn).await?;
                let mut receipts = read_receipts(&tx, &room_id).await?;
                receipts.finish(&token, DeliveryUnknown, None);
                write_receipts(&tx, &room_id, &receipts).await?;
                tx.commit().await.map_err(DbError::from)?;
                Ok::<_, AppCommandError>(())
            }.await;
            if let Err(error) = result {
                tracing::warn!(target: "codeg_lib::group_chat::send", %room_id, %error, "Could not finish group chat compatibility receipt");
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

fn restore_task(
    data_dir: &Path,
    room: &GroupChatRoom,
    rollback: Publication,
    roots: Option<&[PathBuf]>,
) -> Result<(), DbError> {
    let dir = rooms_dir(data_dir, false)?;
    let wiki = room_wiki_dir(&dir, room, false, roots)?;
    let task = wiki.join(TASK_FILE);
    let _guard = guard_parent(&task)?;
    let Some(current) = read_task(&wiki)? else {
        return Ok(());
    };
    if <[u8; 32]>::from(Sha256::digest(current)) == rollback.digest {
        if let Some(previous) = rollback.previous {
            atomic_write(&task, &previous)?;
        } else {
            fs::remove_file(task)?;
        }
    }
    Ok(())
}

pub async fn group_chat_send_receipt(
    conn: &DatabaseConnection,
    data_dir: PathBuf,
    room_id: String,
    client_message_id: String,
) -> Result<Option<GroupChatSendReceipt>, AppCommandError> {
    authority::ensure(conn, &data_dir).await?;
    reconcile_compat_sends(conn, &room_id).await?;
    if let Some(receipt) = compatibility_receipt(conn, &room_id, &client_message_id).await? {
        return Ok(Some(receipt));
    }
    let tx = conn.begin().await.map_err(DbError::from)?;
    let Some(message) = timeline_user_message(&tx, &room_id, &client_message_id).await? else {
        return Ok(None);
    };
    let rows = deliveries::Entity::find()
        .filter(deliveries::Column::RoomId.eq(&room_id))
        .filter(deliveries::Column::SourceMessageId.eq(&message.message_id))
        .filter(deliveries::Column::RequestId.eq(&client_message_id))
        .all(&tx)
        .await
        .map_err(DbError::from)?;
    let [delivery] = rows.as_slice() else {
        return Ok(None);
    };
    let Some(binding_id) = delivery.binding_id.as_ref() else {
        return Ok(None);
    };
    let Some(binding) = sessions::Entity::find_by_id(binding_id)
        .one(&tx)
        .await
        .map_err(DbError::from)?
    else {
        return Ok(None);
    };
    let status = match delivery.status.as_str() {
        "queued" | "reserved" => Queued,
        "sending" => Attempted,
        "running" | "completed" => Received,
        "rejected" | "rejected_budget" | "canceled_policy" => Rejected,
        "canceled" | "not_sent" => NotSent,
        "failed" if delivery.turn_key.is_none() => NotSent,
        _ => DeliveryUnknown,
    };
    tx.commit().await.map_err(DbError::from)?;
    Ok(Some(GroupChatSendReceipt {
        conversation_id: binding.conversation_id,
        connection_id: String::new(),
        status,
        message: delivery.reason_code.clone(),
    }))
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
            group_chat_send_receipt(
                &self.db.conn,
                self.data_dir.clone(),
                self.room.id.clone(),
                token.into(),
            )
            .await
            .unwrap()
            .unwrap()
        }

        fn task(&self) -> String {
            fs::read_to_string(&self.task).unwrap()
        }

        async fn send_timeline(
            &self,
            room: &GroupChatRoom,
            token: &str,
        ) -> Result<crate::models::group_chat::GroupChatSendResult, AppCommandError> {
            super::super::timeline::send(
                super::super::room_run::GroupChatRuntime {
                    conn: self.db.conn.clone(),
                    emitter: EventEmitter::Noop,
                    manager: crate::acp::manager::ConnectionManager::new(),
                    data_dir: self.data_dir.clone(),
                    web: false,
                },
                crate::models::group_chat::GroupChatSendRequest {
                    room_id: room.id.clone(),
                    client_message_id: token.into(),
                    text: "Timeline prompt".into(),
                    mention_member_ids: vec![],
                    blind: Some(false),
                    expected_binding_rev: room.binding_rev.to_string(),
                },
                None,
            )
            .await
        }
    }

    #[tokio::test]
    async fn group_chat_team_compatibility_cannot_replay_a_timeline_token() {
        let f = Fixture::new().await;
        let room = authority::active_room(&f.db.conn, &f.room.id)
            .await
            .unwrap();
        assert_eq!(room.mode, crate::models::group_chat::GroupChatMode::Team);
        let token = "accepted-by-timeline";
        f.send_timeline(&room, token).await.unwrap();

        assert!(f
            .register(token, "compat", "Timeline prompt")
            .await
            .is_none());
        assert!(compatibility_receipt(&f.db.conn, &room.id, token)
            .await
            .unwrap()
            .is_none());
        assert!(!compat_send_in_use(&f.db.conn, &room.id).await.unwrap());
    }

    #[tokio::test]
    async fn group_chat_team_send_entries_interlock_in_both_directions() {
        let f = Fixture::new().await;
        let room = authority::active_room(&f.db.conn, &f.room.id)
            .await
            .unwrap();
        let token = "accepted-by-compat";
        let prompt = f
            .register(token, "compat", "Timeline prompt")
            .await
            .unwrap()
            .receipt();
        for status in [Queued, Attempted, Received] {
            match status {
                Attempted => prompt.attempted().await.unwrap(),
                Received => prompt.received(ReceiptVia::PromptResponse).await,
                _ => {}
            }
            assert_eq!(f.receipt(token).await.status, status);
            assert_eq!(
                f.send_timeline(&room, token).await.unwrap_err().code,
                AppErrorCode::IdempotencyConflict
            );
        }
        assert!(super::super::room_run::latest(&f.db.conn, &room.id)
            .await
            .unwrap()
            .is_none());

        let token = "accepted-by-timeline";
        f.send_timeline(&room, token).await.unwrap();
        assert!(f
            .register(token, "compat", "Timeline prompt")
            .await
            .is_none());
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
        update_room_authoritative(
            &f.db.conn,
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
        update_room_authoritative(
            &f.db.conn,
            &f.data_dir,
            &f.room.id,
            update(vec![same_name.clone()]),
        )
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
            assert!(group_chat_send_receipt(
                &f.db.conn,
                f.data_dir.clone(),
                f.room.id.clone(),
                token.into()
            )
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

    async fn wait_for_receipt(f: &Fixture, token: &str, expected: GroupChatSendStatus) {
        tokio::time::timeout(Duration::from_secs(3), async {
            while f.receipt(token).await.status != expected {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn group_chat_receipt_reconciles_a_dropped_sender() {
        let f = Fixture::new().await;
        let queued = f
            .register("abandoned-before-send", "conn1", "never written")
            .await
            .unwrap();
        drop(queued);
        wait_for_receipt(&f, "abandoned-before-send", NotSent).await;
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
        drop(attempted);
        wait_for_receipt(&f, "abandoned-after-attempt", DeliveryUnknown).await;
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
