//! SQLite room authority, legacy cutover, and compatibility projection.

use std::collections::HashMap;

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, DatabaseTransaction, QueryOrder, QuerySelect, Value,
};
use serde::{Deserialize, Serialize};

use super::*;
use crate::{
    acp::execution_identity::ExecutionIdentity,
    db::{
        entities::{
            app_metadata, folder, group_chat_room_state as states, room_member_session as members,
        },
        service::{
            agent_setting_service::load_agent_envs,
            app_metadata_service::{get_value_conn, upsert_value},
        },
    },
    parsers::{build_agent_parser, message_turn_count},
};

pub(crate) const EPOCH_KEY: &str = "group_chat.authority_epoch";
const PROJECTION_KEY: &str = "group_chat.projection_rev";

pub(super) fn sql(text: &str, values: impl IntoIterator<Item = Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, text, values)
}

pub(crate) async fn is_authoritative(conn: &impl ConnectionTrait) -> Result<bool, DbError> {
    match get_value_conn(conn, EPOCH_KEY).await?.as_deref() {
        None => Ok(false),
        Some("1") => Ok(true),
        Some(_) => Err(DbError::Migration(
            "Unsupported group chat authority epoch".into(),
        )),
    }
}

pub(crate) fn owned_conversation_binding() -> sea_orm::sea_query::SimpleExpr {
    sea_orm::sea_query::Expr::cust(
        "EXISTS (SELECT 1 FROM room_member_session AS owned_binding
         WHERE owned_binding.conversation_id = conversation.id
           AND owned_binding.room_id = conversation.group_room_id
           AND owned_binding.ownership = 'owned')",
    )
}

pub(super) async fn writer(
    conn: &DatabaseConnection,
) -> Result<DatabaseTransaction, AppCommandError> {
    let tx = conn.begin().await.map_err(DbError::from)?;
    let enabled = tx
        .query_one(sql("PRAGMA foreign_keys", []))
        .await
        .map_err(DbError::from)?
        .map(|row| row.try_get::<i32>("", "foreign_keys"))
        .transpose()
        .map_err(DbError::from)?;
    if enabled != Some(1) {
        return Err(AppCommandError::database_error(
            "SQLite foreign keys are disabled",
        ));
    }
    // Start as a writer before reading any snapshots which a competing writer could invalidate.
    tx.execute_unprepared("UPDATE group_chat_room_state SET state_rev = state_rev WHERE 0")
        .await
        .map_err(DbError::from)?;
    Ok(tx)
}

pub(crate) async fn ensure(
    conn: &DatabaseConnection,
    data_dir: &Path,
) -> Result<(), AppCommandError> {
    if cutover(conn, data_dir, true).await? {
        project_best_effort(conn, data_dir).await;
    }
    Ok(())
}

pub(crate) async fn ensure_after_restore(
    conn: &DatabaseConnection,
    data_dir: &Path,
    has_restored_rooms: bool,
) -> Result<(), AppCommandError> {
    cutover(conn, data_dir, has_restored_rooms).await?;
    super::timeline::quarantine_restored_execution(conn).await?;
    if has_restored_rooms {
        crate::commands::backup::restore::rebase_internal_room_wikis(conn, data_dir).await?;
    }
    write_projection(conn, data_dir, true, true).await
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LegacyHistory {
    pub(super) conversation_id: i32,
    pub(super) external_id: Option<String>,
    pub(super) message_count: Option<u32>,
}

async fn legacy_history_cutoffs(
    conn: &DatabaseConnection,
    rooms: &[GroupChatRoom],
) -> Result<HashMap<(i32, String, String), u32>, DbError> {
    let linked_ids: HashSet<_> = rooms
        .iter()
        .filter_map(|room| room.conversation_id)
        .collect();
    if linked_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let linked = conversation::Entity::find()
        .filter(conversation::Column::Id.is_in(linked_ids))
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(conversation::Column::ExternalId.is_not_null())
        .all(conn)
        .await?;
    let envs = load_agent_envs(conn).await;
    // The DB counter can lag the native transcript. Freeze the visible prefix
    // using the same parser as a history read, before claiming SQLite's writer.
    Ok(tokio::task::spawn_blocking(move || {
        linked
            .into_iter()
            .filter_map(|row| {
                let external_id = row.external_id.filter(|id| !id.trim().is_empty())?;
                let agent = AgentType::from_wire(&row.agent_type)?;
                let detail = build_agent_parser(agent, &envs.get(agent))
                    .get_conversation(&external_id)
                    .ok()?;
                if detail.summary.id != external_id {
                    return None;
                }
                Some((
                    (row.id, row.agent_type, external_id),
                    message_turn_count(&detail.turns),
                ))
            })
            .collect()
    })
    .await
    .unwrap_or_default())
}

async fn cutover(
    conn: &DatabaseConnection,
    data_dir: &Path,
    read_legacy_projection: bool,
) -> Result<bool, AppCommandError> {
    if is_authoritative(conn).await? {
        return Ok(false);
    }
    // Disk may only seed an as-yet uninitialized DB. No DB transaction is open here.
    let (legacy, legacy_sends) = if read_legacy_projection {
        let known_room_ids = states::Entity::find()
            .select_only()
            .column(states::Column::RoomId)
            .into_tuple::<String>()
            .all(conn)
            .await
            .map_err(DbError::from)?;
        let data_dir = data_dir.to_owned();
        let snapshot = run_blocking(move || {
            let Some(dir) = missing(rooms_dir(&data_dir, false))? else {
                return Ok((Vec::new(), Vec::new()));
            };
            let _projection_lock = lock_rooms(&dir)?;
            let legacy = load_rooms(&dir)?;
            let ids: HashSet<_> = legacy
                .iter()
                .map(|room| room.id.clone())
                .chain(known_room_ids)
                .collect();
            let sends = ids
                .into_iter()
                .map(|id| send::read_legacy_sends(&dir, &id).map(|sends| (id, sends)))
                .collect::<Result<Vec<_>, _>>()?;
            Ok((legacy, sends))
        })
        .await;
        match snapshot {
            Ok(snapshot) => snapshot,
            // A concurrent host can finish the cutover while we wait for its
            // projection lock. A v2 file is valid after the epoch is durable.
            Err(_) if is_authoritative(conn).await? => return Ok(false),
            Err(error) => return Err(error),
        }
    } else {
        (Vec::new(), Vec::new())
    };
    let history_cutoffs = legacy_history_cutoffs(conn, &legacy).await?;
    let tx = writer(conn).await?;
    if is_authoritative(&tx).await? {
        return Ok(false);
    }
    for mut room in legacy {
        single_component(&room.id).map_err(command_error)?;
        binding::import_legacy_recovery(&tx, &mut room).await?;
        normalize_legacy_folder(&tx, &mut room).await?;
        let linked = match room.conversation_id {
            Some(id) => conversation::Entity::find_by_id(id)
                .one(&tx)
                .await
                .map_err(DbError::from)?,
            None => None,
        };
        let history = linked
            .as_ref()
            .map(|row| {
                let message_count = row.external_id.as_ref().and_then(|external_id| {
                    history_cutoffs
                        .get(&(row.id, row.agent_type.clone(), external_id.clone()))
                        .copied()
                });
                encode(&LegacyHistory {
                    conversation_id: row.id,
                    external_id: row.external_id.clone(),
                    message_count,
                })
            })
            .transpose()?;
        let owned = conversation::Entity::find()
            .filter(conversation::Column::GroupRoomId.eq(&room.id))
            .order_by_asc(conversation::Column::Id)
            .all(&tx)
            .await
            .map_err(DbError::from)?;
        let mut live = owned.iter().filter(|row| row.deleted_at.is_none());
        // Pre-cutover only the lead was ever bound. A persisted reference to a
        // different owner's row stays solely in the frozen history anchor.
        let candidate = match linked.as_ref() {
            Some(row) => live.find(|owned| owned.id == row.id),
            None => live.next().filter(|_| live.next().is_none()),
        };
        let candidate = if let Some(row) = candidate {
            (check_conversation_folder(&tx, &room, row).await?
                && row.agent_type == room.lead.agent_type)
                .then_some(row.id)
        } else {
            None
        };
        room.conversation_id = None;
        let lifecycle = if room.deleting { "deleting" } else { "active" };
        write_room(&tx, &room, lifecycle, history).await?;
        // Before cutover all room-owned sessions were created for the lead. Keep
        // ambiguous and retired rows in that lineage for whole-room cleanup.
        let mut epoch = 0_i64;
        for row in owned.iter().filter(|row| Some(row.id) != candidate) {
            epoch += 1;
            insert_member(
                &tx,
                &room.id,
                &room.lead.id,
                row.id,
                epoch,
                Some(timestamp(Utc::now())),
            )
            .await?;
        }
        if let Some(id) = candidate {
            insert_member(&tx, &room.id, &room.lead.id, id, epoch + 1, None).await?;
        }
    }
    // Earlier versions inserted run-only anchors before a room could disappear.
    // Keep the historical foreign-key parent, dropping it from admission and lists.
    tx.execute(sql(
        "UPDATE group_chat_room_state SET lifecycle = 'deleted', deleted_at = ?
         WHERE config_json = '{}'",
        [timestamp(Utc::now()).into()],
    ))
    .await
    .map_err(DbError::from)?;
    for (room_id, sends) in legacy_sends {
        send::import_legacy_sends(&tx, &room_id, sends).await?;
    }
    upsert_value(&tx, EPOCH_KEY, "1").await?;
    bump_projection(&tx).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(true)
}

async fn normalize_legacy_folder(
    tx: &DatabaseTransaction,
    room: &mut GroupChatRoom,
) -> Result<(), AppCommandError> {
    let registered = match (room.folder_id, room.workspace_path.as_deref()) {
        (Some(id), _) => folder::Entity::find().filter(folder::Column::Id.eq(id)),
        (None, Some(path)) => folder::Entity::find().filter(folder::Column::Path.eq(path)),
        (None, None) => return Ok(()),
    }
    .filter(folder::Column::DeletedAt.is_null())
    .filter(folder::Column::Kind.eq(folder::FolderKind::Regular))
    .one(tx)
    .await
    .map_err(DbError::from)?;
    if let Some(folder) = registered {
        room.folder_id = Some(folder.id);
        room.workspace_path.get_or_insert(folder.path);
    } else {
        room.folder_id = None;
        if let Some(unconfirmed) = room.workspace_path.take() {
            // Preserve the authorization scope even if this path never had a
            // registered folder. Migration cannot grant Web access to it.
            upsert_value(tx, &legacy_workspace_key(&room.id), &unconfirmed).await?;
            room.wiki_workspace_path.get_or_insert(unconfirmed);
        }
    }
    Ok(())
}

fn legacy_workspace_key(room_id: &str) -> String {
    format!("group_chat.unconfirmed_workspace.{}", room_key(room_id))
}

pub(super) async fn legacy_workspace_scope(
    conn: &impl ConnectionTrait,
    room_id: &str,
) -> Result<Option<PathBuf>, DbError> {
    Ok(get_value_conn(conn, &legacy_workspace_key(room_id))
        .await?
        .map(PathBuf::from))
}

pub(super) async fn clear_legacy_workspace_scope(
    conn: &impl ConnectionTrait,
    room_id: &str,
) -> Result<(), DbError> {
    app_metadata::Entity::delete_many()
        .filter(app_metadata::Column::Key.eq(legacy_workspace_key(room_id)))
        .exec(conn)
        .await?;
    Ok(())
}

fn encode(value: &impl Serialize) -> Result<String, DbError> {
    serde_json::to_string(value).map_err(|error| DbError::Migration(error.to_string()))
}

pub(super) async fn write_room(
    tx: &DatabaseTransaction,
    room: &GroupChatRoom,
    lifecycle: &str,
    history: Option<String>,
) -> Result<(), AppCommandError> {
    let mut config = room.clone();
    config.conversation_id = None;
    config.deleting = false;
    let config = encode(&config)?;
    tx.execute(sql(
        "INSERT INTO group_chat_room_state
         (room_id, updated_at, lifecycle, binding_rev, folder_id, workspace_path, wiki_workspace_path,
          config_json, legacy_history_ref_json)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(room_id) DO UPDATE SET updated_at = excluded.updated_at,
          state_rev = state_rev + 1, lifecycle = excluded.lifecycle,
          binding_rev = excluded.binding_rev, folder_id = excluded.folder_id,
          workspace_path = excluded.workspace_path, wiki_workspace_path = excluded.wiki_workspace_path,
          config_json = excluded.config_json,
          legacy_history_ref_json = COALESCE(group_chat_room_state.legacy_history_ref_json,
                                            excluded.legacy_history_ref_json)",
        [
            room.id.clone().into(), room.updated_at.clone().into(), lifecycle.into(),
            room.binding_rev.into(), room.folder_id.into(), room.workspace_path.clone().into(),
            room.wiki_workspace_path.clone().into(), config.into(), history.into(),
        ],
    ))
    .await
    .map_err(DbError::from)?;
    Ok(())
}

pub(super) async fn state_row(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<states::Model, AppCommandError> {
    states::Entity::find_by_id(id)
        .filter(states::Column::ConfigJson.ne("{}"))
        .one(conn)
        .await
        .map_err(DbError::from)?
        .ok_or_else(|| command_error(room_not_found(id)))
}

pub(super) async fn from_state(
    conn: &impl ConnectionTrait,
    state: states::Model,
) -> Result<GroupChatRoom, AppCommandError> {
    let mut room: GroupChatRoom = serde_json::from_str(&state.config_json)
        .map_err(|_| AppCommandError::database_error("Invalid group chat room configuration"))?;
    room.id = state.room_id;
    room.binding_rev = state.binding_rev;
    room.folder_id = state.folder_id;
    room.workspace_path = state.workspace_path;
    room.wiki_workspace_path = state.wiki_workspace_path;
    room.updated_at = state.updated_at;
    room.deleting = matches!(state.lifecycle.as_str(), "deleting" | "deleted");
    room.conversation_id = live_member(conn, &room.id, &room.lead.id)
        .await?
        .map(|row| row.conversation_id);
    Ok(room)
}

pub(crate) async fn room(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<GroupChatRoom, AppCommandError> {
    let state = state_row(conn, id).await?;
    if state.lifecycle == "deleted" {
        return Err(command_error(room_not_found(id)));
    }
    from_state(conn, state).await
}

pub(crate) async fn active_room(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<GroupChatRoom, AppCommandError> {
    let state = state_row(conn, id).await?;
    require_lifecycle(&state.lifecycle)?;
    from_state(conn, state).await
}

fn require_lifecycle(lifecycle: &str) -> Result<(), AppCommandError> {
    match lifecycle {
        "active" => Ok(()),
        "rebinding" => Err(AppCommandError::new(
            AppErrorCode::RoomRebinding,
            "Group chat project switch is in progress",
        )),
        _ => Err(command_error(DbError::RoomDeleting)),
    }
}

pub(super) async fn all_rooms(
    conn: &impl ConnectionTrait,
) -> Result<Vec<GroupChatRoom>, AppCommandError> {
    let rows = states::Entity::find()
        .filter(states::Column::Lifecycle.is_in(["active", "deleting"]))
        .filter(states::Column::ConfigJson.ne("{}"))
        .all(conn)
        .await
        .map_err(DbError::from)?;
    let mut rooms = Vec::with_capacity(rows.len());
    for row in rows {
        rooms.push(from_state(conn, row).await?);
    }
    rooms.sort_by(|a, b| (&a.created_at, &a.id).cmp(&(&b.created_at, &b.id)));
    Ok(rooms)
}

async fn projection_revision(conn: &impl ConnectionTrait) -> Result<i64, DbError> {
    get_value_conn(conn, PROJECTION_KEY)
        .await?
        .map_or(Ok(0), |value| {
            value
                .parse()
                .map_err(|_| DbError::Migration("Invalid group chat projection revision".into()))
        })
}

pub(crate) async fn bump_projection(tx: &impl ConnectionTrait) -> Result<(), DbError> {
    let next = projection_revision(tx)
        .await?
        .checked_add(1)
        .ok_or_else(|| DbError::Migration("Group chat projection revision overflow".into()))?;
    upsert_value(tx, PROJECTION_KEY, &next.to_string()).await
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Projection {
    schema_version: u8,
    projection_rev: String,
    rooms: Vec<ProjectionRoom>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectionRoom {
    #[serde(flatten)]
    room: GroupChatRoom,
    state_rev: Option<String>,
    mention_policy: Option<crate::models::group_chat::GroupChatMentionPolicySnapshot>,
}

#[cfg(test)]
pub(super) fn read_test_projection(dir: &Path) -> Result<Vec<GroupChatRoom>, DbError> {
    match load_rooms(dir) {
        Ok(rooms) => Ok(rooms),
        Err(_) => {
            let (_, file) = open_checked_file(dir, Path::new("rooms.json"))?;
            let projection: Projection = serde_json::from_reader(file).map_err(io::Error::from)?;
            Ok(projection.rooms.into_iter().map(|row| row.room).collect())
        }
    }
}

pub(crate) async fn project(
    conn: &DatabaseConnection,
    data_dir: &Path,
    force: bool,
) -> Result<(), AppCommandError> {
    write_projection(conn, data_dir, force, false).await
}

async fn write_projection(
    conn: &DatabaseConnection,
    data_dir: &Path,
    force: bool,
    restoring: bool,
) -> Result<(), AppCommandError> {
    let tx = conn.begin().await.map_err(DbError::from)?;
    let projection_rev = projection_revision(&tx).await?;
    let mut rooms = Vec::new();
    for row in states::Entity::find()
        .filter(states::Column::Lifecycle.is_in(["active", "deleting"]))
        .filter(states::Column::ConfigJson.ne("{}"))
        .all(&tx).await.map_err(DbError::from)?
    {
        let policy = super::timeline::mention::snapshot(&row);
        rooms.push(ProjectionRoom {
            room: from_state(&tx, row).await?,
            state_rev: Some(policy.state_rev.clone()),
            mention_policy: Some(policy),
        });
    }
    rooms.sort_by(|a, b| (&a.room.created_at, &a.room.id).cmp(&(&b.room.created_at, &b.room.id)));
    tx.commit().await.map_err(DbError::from)?;
    let projected_rooms = rooms
        .iter()
        .map(|row| (row.room.id.clone(), row.room.binding_rev))
        .collect::<Vec<_>>();
    let snapshot = Projection {
        schema_version: 2,
        projection_rev: projection_rev.to_string(),
        rooms,
    };
    let data_dir = data_dir.to_owned();
    run_blocking(move || {
        let dir = rooms_dir(&data_dir, true)?;
        let _lock = lock_rooms(&dir)?;
        let name = Path::new("rooms.json");
        let current = missing(open_checked_file(&dir, name))?
            .and_then(|(_, file)| serde_json::from_reader::<_, Projection>(file).ok())
            .filter(|current| current.schema_version == 2);
        let current_rev = current.as_ref().and_then(|current| current.projection_rev.parse::<i64>().ok());
        if !restoring
            && current_rev.is_some_and(|current| {
                current > projection_rev || (current == projection_rev && !force)
            })
        {
            return Ok(());
        }
        if !restoring && current.as_ref().is_some_and(|current| {
            let revisions: HashMap<_, _> = current.rooms.iter().filter_map(|row| {
                Some((row.room.id.as_str(), row.state_rev.as_deref()?.parse::<i64>().ok()?))
            }).collect();
            snapshot.rooms.iter().any(|row| {
                row.state_rev.as_deref().and_then(|rev| rev.parse::<i64>().ok())
                    .is_some_and(|rev| revisions.get(row.room.id.as_str()).is_some_and(|old| *old > rev))
            })
        }) {
            return Ok(());
        }
        let bytes = serde_json::to_vec_pretty(&snapshot).map_err(io::Error::from)?;
        atomic_write(&dir.join(name), &bytes)
    })
    .await?;
    // This transaction starts only after the external projection lock is gone.
    for (room_id, binding_rev) in projected_rooms {
        conn.execute(sql(
            "UPDATE group_chat_binding_recovery
             SET state = CASE WHEN to_rev = ? THEN 'projected' ELSE 'superseded' END, projected_at = ?
             WHERE room_id = ? AND state = 'committed' AND to_rev <= ?",
            [binding_rev.into(), timestamp(Utc::now()).into(), room_id.into(), binding_rev.into()],
        ))
        .await.map_err(DbError::from)?;
    }
    Ok(())
}

pub(super) async fn project_best_effort(conn: &DatabaseConnection, data_dir: &Path) {
    if let Err(error) = project(conn, data_dir, false).await {
        tracing::warn!(%error, "Group chat SQLite commit is awaiting projection");
    }
}

pub(crate) async fn live_member(
    conn: &impl ConnectionTrait,
    room_id: &str,
    member_id: &str,
) -> Result<Option<members::Model>, DbError> {
    Ok(members::Entity::find()
        .filter(members::Column::RoomId.eq(room_id))
        .filter(members::Column::MemberId.eq(member_id))
        .filter(members::Column::Ownership.eq("owned"))
        .filter(members::Column::RetiredAt.is_null())
        .one(conn)
        .await?)
}

pub(crate) async fn previous_native_session(
    conn: &impl ConnectionTrait,
    binding: &members::Model,
    agent: AgentType,
) -> Result<Option<String>, DbError> {
    let row = conn
        .query_one(sql(
            "SELECT c.external_id FROM room_member_session AS binding
         JOIN conversation c ON c.id = binding.conversation_id AND c.group_room_id = binding.room_id
         WHERE binding.room_id = ? AND binding.member_id = ? AND binding.session_epoch < ?
           AND binding.retired_at IS NOT NULL AND binding.ownership = 'owned'
           AND c.external_id IS NOT NULL AND c.agent_type = ? AND c.deleted_at IS NULL
         ORDER BY binding.session_epoch DESC LIMIT 1",
            [
                binding.room_id.clone().into(),
                binding.member_id.clone().into(),
                binding.session_epoch.into(),
                agent.as_wire().into_owned().into(),
            ],
        ))
        .await?;
    Ok(row.map(|row| row.try_get("", "external_id")).transpose()?)
}

pub(super) async fn live_binding(
    conn: &impl ConnectionTrait,
    room_id: &str,
    conversation_id: i32,
) -> Result<members::Model, AppCommandError> {
    find_live_binding(conn, room_id, conversation_id)
        .await?
        .ok_or_else(|| command_error(DbError::GroupChatSessionChanged))
}

pub(super) async fn find_live_binding(
    conn: &impl ConnectionTrait,
    room_id: &str,
    conversation_id: i32,
) -> Result<Option<members::Model>, DbError> {
    Ok(members::Entity::find()
        .filter(members::Column::RoomId.eq(room_id))
        .filter(members::Column::ConversationId.eq(conversation_id))
        .filter(members::Column::Ownership.eq("owned"))
        .filter(members::Column::RetiredAt.is_null())
        .one(conn)
        .await?)
}

async fn insert_member(
    tx: &DatabaseTransaction,
    room_id: &str,
    member_id: &str,
    conversation_id: i32,
    epoch: i64,
    retired_at: Option<String>,
) -> Result<members::Model, DbError> {
    Ok(members::ActiveModel {
        binding_id: Set(Uuid::new_v4().to_string()),
        room_id: Set(room_id.to_owned()),
        member_id: Set(member_id.to_owned()),
        conversation_id: Set(conversation_id),
        ownership: Set("owned".into()),
        session_epoch: Set(epoch),
        last_seen_seq: Set(0),
        created_at: Set(timestamp(Utc::now())),
        retired_at: Set(retired_at),
    }
    .insert(tx)
    .await?)
}

async fn check_conversation_folder(
    conn: &impl ConnectionTrait,
    room: &GroupChatRoom,
    row: &conversation::Model,
) -> Result<bool, DbError> {
    let Some(folder) = folder::Entity::find_by_id(row.folder_id)
        .filter(folder::Column::DeletedAt.is_null())
        .one(conn)
        .await?
    else {
        return Ok(false);
    };
    Ok(match room.folder_id {
        Some(id) => id == folder.id && folder.kind == folder::FolderKind::Regular,
        None => folder.kind == folder::FolderKind::Chat,
    })
}

fn validate_member(
    room: &GroupChatRoom,
    expected: &GroupMemberSpec,
) -> Result<(), AppCommandError> {
    if std::iter::once(&room.lead)
        .chain(&room.members)
        .any(|member| member == expected)
    {
        Ok(())
    } else {
        Err(command_error(DbError::GroupChatSessionChanged))
    }
}

async fn reuse_member(
    conn: &impl ConnectionTrait,
    room: &GroupChatRoom,
    member: &GroupMemberSpec,
) -> Result<Option<members::Model>, AppCommandError> {
    let Some(binding) = live_member(conn, &room.id, &member.id).await? else {
        return Ok(None);
    };
    let row = super::verify_live_binding(conn, &room.id, binding.conversation_id, true).await?;
    if check_conversation_folder(conn, room, &row).await? && row.agent_type == member.agent_type {
        Ok(Some(binding))
    } else {
        Err(command_error(DbError::GroupChatSessionChanged))
    }
}

async fn promote_empty_legacy_workspace(
    conn: &DatabaseConnection,
    data_dir: &Path,
    room: &GroupChatRoom,
    row: &conversation::Model,
    folder: &folder::Model,
) -> Result<(), AppCommandError> {
    if room.folder_id.is_some() || row.external_id.is_some() || row.message_count != 0
        || folder.kind != folder::FolderKind::Chat
    {
        return Ok(());
    }
    let tx = writer(conn).await?;
    let current = active_room(&tx, &room.id).await?;
    binding::check_binding_rev(&current, room.binding_rev)?;
    let eligible = tx.query_one(sql(
        "SELECT 1 FROM conversation c JOIN folder f ON f.id = c.folder_id
         WHERE c.id = ? AND c.group_room_id = ? AND c.external_id IS NULL AND c.message_count = 0
           AND c.deleted_at IS NULL AND f.path = ? AND f.kind = 'chat'
           AND NOT EXISTS (SELECT 1 FROM conversation shared WHERE shared.folder_id = f.id AND shared.id <> c.id)
           AND NOT EXISTS (SELECT 1 FROM opened_tab WHERE conversation_id = c.id)
           AND NOT EXISTS (SELECT 1 FROM room_run WHERE room_id = c.group_room_id
               AND state IN ('active','collecting','stopping'))",
        [row.id.into(), room.id.as_str().into(), folder.path.as_str().into()],
    )).await.map_err(DbError::from)?.is_some();
    if !eligible {
        return Ok(());
    }

    let old = PathBuf::from(&folder.path);
    let data_dir = data_dir.to_owned();
    let room_id = room.id.clone();
    let replacement = run_blocking(move || {
        let root = data_dir.canonicalize()?.join("chat-sessions");
        let Some(path) = missing(old.canonicalize())? else { return Ok(None); };
        let Ok(relative) = path.strip_prefix(&root) else { return Ok(None); };
        let components: Vec<_> = relative.components().collect();
        let [Component::Normal(date), Component::Normal(id)] = components.as_slice() else { return Ok(None); };
        if !date.to_str().is_some_and(|name| chrono::NaiveDate::parse_from_str(name, "%Y-%m-%d").is_ok())
            || !id.to_str().is_some_and(|name| Uuid::try_parse(name).is_ok())
            || is_link(&fs::symlink_metadata(&old)?)
            || fs::read_dir(&path)?.next().is_some()
        {
            return Ok(None);
        }
        stage_room_workspace(&data_dir, &room_id).map(Some)
    }).await?;
    if let Some(path) = replacement {
        let mut updated: folder::ActiveModel = folder.clone().into();
        updated.path = Set(path);
        updated.updated_at = Set(Utc::now());
        updated.update(&tx).await.map_err(DbError::from)?;
        touch_room(&tx, &room.id).await?;
    }
    tx.commit().await.map_err(DbError::from)?;
    Ok(())
}

pub(crate) async fn open_member(
    conn: &DatabaseConnection,
    data_dir: &Path,
    expected: &GroupChatRoom,
    member: &GroupMemberSpec,
) -> Result<members::Model, AppCommandError> {
    ensure(conn, data_dir).await?;
    let room = active_room(conn, &expected.id).await?;
    binding::check_binding_rev(&room, expected.binding_rev)?;
    validate_member(&room, member)?;
    if let Some(binding) = reuse_member(conn, &room, member).await? {
        let row = super::verify_live_binding(conn, &room.id, binding.conversation_id, true).await?;
        let folder = folder::Entity::find_by_id(row.folder_id)
            .one(conn)
            .await
            .map_err(DbError::from)?
            .ok_or_else(|| command_error(DbError::GroupChatSessionChanged))?;
        admission::check_working_dir(conn, &room, folder.id, Path::new(&folder.path)).await?;
        promote_empty_legacy_workspace(conn, data_dir, &room, &row, &folder).await?;
        return Ok(binding);
    }
    let title = if room.lead.id == member.id {
        room.title.clone()
    } else {
        format!("{} · {}", room.title, member.name)
    };
    let agent = AgentType::from_wire(&member.agent_type)
        .ok_or_else(|| AppCommandError::invalid_input("Unknown group chat member agent"))?;
    let (folder, scratch, branch) =
        if let (Some(id), Some(path)) = (room.folder_id, &room.workspace_path) {
            let folder = folder::Entity::find_by_id(id)
                .one(conn)
                .await
                .map_err(DbError::from)?
                .ok_or_else(|| command_error(DbError::GroupChatSessionChanged))?;
            admission::check_working_dir(conn, &room, id, Path::new(path)).await?;
            let branch = detect_git_branch(&folder.path).await;
            (Some(folder), None, branch)
        } else {
            let data_dir = data_dir.to_owned();
            let room_id = room.id.clone();
            let scratch = run_blocking(move || stage_room_workspace(&data_dir, &room_id)).await?;
            (None, Some(scratch), None)
        };
    let result = async {
        let tx = writer(conn).await?;
        let current = active_room(&tx, &room.id).await?;
        binding::check_binding_rev(&current, expected.binding_rev)?;
        validate_member(&current, member)?;
        if let Some(binding) = reuse_member(&tx, &current, member).await? {
            return Ok((binding, false));
        }
        let (folder_id, kind) = if let Some(folder) = folder {
            if !folder::Entity::find_by_id(folder.id)
                .filter(folder::Column::DeletedAt.is_null())
                .one(&tx)
                .await
                .map_err(DbError::from)?
                .is_some_and(|row| {
                    row.path == folder.path && row.kind == folder::FolderKind::Regular
                })
            {
                return Err(command_error(DbError::GroupChatSessionChanged));
            }
            (folder.id, ConversationKind::Regular)
        } else {
            let folder = folder_service::add_chat_folder(
                &tx,
                scratch.as_deref().expect("scratch is staged"),
            )
            .await?;
            (folder.id, ConversationKind::Chat)
        };
        let row = conversation_service::create_group_owned(
            &tx,
            folder_id,
            agent,
            Some(title),
            branch,
            kind,
            &room.id,
        )
        .await?;
        let epoch = members::Entity::find()
            .filter(members::Column::RoomId.eq(&room.id))
            .filter(members::Column::MemberId.eq(&member.id))
            .order_by_desc(members::Column::SessionEpoch)
            .select_only()
            .column(members::Column::SessionEpoch)
            .into_tuple::<i64>()
            .one(&tx)
            .await
            .map_err(DbError::from)?
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| AppCommandError::database_error("Group chat session epoch overflow"))?;
        let binding = insert_member(&tx, &room.id, &member.id, row.id, epoch, None).await?;
        touch_room(&tx, &room.id).await?;
        tx.commit().await.map_err(DbError::from)?;
        Ok::<_, AppCommandError>((binding, true))
    }
    .await;
    if !matches!(&result, Ok((_, true))) {
        if let Some(path) = scratch {
            let _ = run_blocking(move || {
                let _ = fs::remove_dir(path);
                Ok(())
            })
            .await;
        }
    } else {
        project_best_effort(conn, data_dir).await;
    }
    result.map(|(binding, _)| binding)
}

async fn touch_room(conn: &impl ConnectionTrait, room_id: &str) -> Result<(), DbError> {
    conn.execute(sql("UPDATE group_chat_room_state SET state_rev = state_rev + 1, updated_at = ? WHERE room_id = ?",
        [timestamp(Utc::now()).into(), room_id.into()])).await?;
    bump_projection(conn).await
}

pub(crate) async fn retire_member(
    conn: &DatabaseConnection,
    binding: &members::Model,
) -> Result<(), AppCommandError> {
    let tx = writer(conn).await?;
    active_room(&tx, &binding.room_id).await?;
    if retire_binding(&tx, binding, false).await? {
        touch_room(&tx, &binding.room_id).await?;
    }
    tx.commit().await.map_err(DbError::from)?;
    Ok(())
}

pub(super) async fn retire_binding(
    conn: &impl ConnectionTrait,
    binding: &members::Model,
    release: bool,
) -> Result<bool, DbError> {
    let result = conn
        .execute(sql(
            "UPDATE room_member_session SET retired_at = COALESCE(retired_at, ?), ownership = ?
         WHERE binding_id = ? AND room_id = ? AND conversation_id = ? AND session_epoch = ?
           AND ownership = 'owned' AND (retired_at IS NULL OR ?)",
            [
                timestamp(Utc::now()).into(),
                (if release { "released" } else { "owned" }).into(),
                binding.binding_id.clone().into(),
                binding.room_id.clone().into(),
                binding.conversation_id.into(),
                binding.session_epoch.into(),
                release.into(),
            ],
        ))
        .await?;
    Ok(result.rows_affected() == 1)
}

pub(crate) async fn retire_deleted(
    conn: &impl ConnectionTrait,
    conversation_id: i32,
) -> Result<(), DbError> {
    if !is_authoritative(conn).await? {
        return Ok(());
    }
    let entry = members::Entity::find()
        .filter(members::Column::ConversationId.eq(conversation_id))
        .filter(members::Column::Ownership.eq("owned"))
        .one(conn)
        .await?;
    if let Some(binding) = entry {
        if retire_binding(conn, &binding, true).await? {
            touch_room(conn, &binding.room_id).await?;
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct RoomUse {
    token: String,
    binding_rev: i64,
    owner: ExecutionIdentity,
}

pub(super) struct RoomReservation {
    conn: DatabaseConnection,
    key: String,
    encoded: String,
    released: bool,
}

impl Drop for RoomReservation {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let conn = self.conn.clone();
        let key = self.key.clone();
        let encoded = self.encoded.clone();
        runtime.spawn(async move {
            for delay in [0, 50, 200, 1000] {
                if delay != 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                match clear_reservation(&conn, &key, &encoded).await {
                    Ok(()) => return,
                    Err(error) if delay == 1000 => {
                        tracing::warn!(%error, "Could not release group chat reservation");
                    }
                    Err(_) => {}
                }
            }
        });
    }
}

pub(crate) struct WikiReservation {
    reservation: RoomReservation,
    pub(crate) room: GroupChatRoom,
}

impl WikiReservation {
    pub(crate) async fn release(mut self) -> Result<(), AppCommandError> {
        self.reservation.release().await?;
        Ok(())
    }
}

impl RoomReservation {
    async fn record(
        conn: &DatabaseConnection,
        tx: &DatabaseTransaction,
        key: String,
        usage: RoomUse,
    ) -> Result<Self, DbError> {
        let encoded = encode(&usage)?;
        upsert_value(tx, &key, &encoded).await?;
        Ok(Self {
            conn: conn.clone(),
            key,
            encoded,
            released: false,
        })
    }

    async fn release(&mut self) -> Result<(), DbError> {
        clear_reservation(&self.conn, &self.key, &self.encoded).await?;
        self.released = true;
        Ok(())
    }
}

fn wiki_key(room_id: &str) -> String {
    format!("group_chat.wiki_use.{}", room_key(room_id))
}

async fn clear_reservation(
    conn: &impl ConnectionTrait,
    key: &str,
    encoded: &str,
) -> Result<(), DbError> {
    app_metadata::Entity::delete_many()
        .filter(app_metadata::Column::Key.eq(key))
        .filter(app_metadata::Column::Value.eq(encoded))
        .exec(conn)
        .await?;
    Ok(())
}

pub(super) async fn reap_wiki_use(
    conn: &DatabaseConnection,
    room_id: &str,
) -> Result<(), AppCommandError> {
    let key = wiki_key(room_id);
    if let Some(raw) = get_value_conn(conn, &key).await? {
        let using: RoomUse = serde_json::from_str(&raw)
            .map_err(|_| AppCommandError::database_error("Invalid group chat Wiki reservation"))?;
        if using.owner.reconcile_release().await? {
            clear_reservation(conn, &key, &raw).await?;
        }
    }
    Ok(())
}

fn activity_prefix(room_id: &str) -> String {
    format!("group_chat.room_activity.{}.", room_key(room_id))
}

fn activity_reservations(room_id: &str) -> sea_orm::Select<app_metadata::Entity> {
    app_metadata::Entity::find()
        .filter(app_metadata::Column::Key.starts_with(activity_prefix(room_id)))
        .filter(app_metadata::Column::DeletedAt.is_null())
}

pub(super) async fn activity_in_use(
    conn: &impl ConnectionTrait,
    room_id: &str,
) -> Result<bool, DbError> {
    Ok(activity_reservations(room_id).one(conn).await?.is_some())
}

pub(super) async fn reap_activity(
    conn: &DatabaseConnection,
    room_id: &str,
) -> Result<(), AppCommandError> {
    for row in activity_reservations(room_id)
        .all(conn)
        .await
        .map_err(DbError::from)?
    {
        let usage: RoomUse = serde_json::from_str(&row.value).map_err(|_| {
            AppCommandError::database_error("Invalid group chat activity reservation")
        })?;
        if usage.owner.reconcile_release().await? {
            clear_reservation(conn, &row.key, &row.value).await?;
        }
    }
    Ok(())
}

pub(super) async fn reserve_activity(
    conn: &DatabaseConnection,
    tx: &DatabaseTransaction,
    room: &GroupChatRoom,
    owner: ExecutionIdentity,
) -> Result<RoomReservation, DbError> {
    let token = Uuid::new_v4().to_string();
    let key = format!("{}{}", activity_prefix(&room.id), token);
    RoomReservation::record(
        conn,
        tx,
        key,
        RoomUse {
            token,
            binding_rev: room.binding_rev,
            owner,
        },
    )
    .await
}

pub(super) async fn wiki_in_use(
    conn: &impl ConnectionTrait,
    room_id: &str,
) -> Result<bool, DbError> {
    Ok(get_value_conn(conn, &wiki_key(room_id)).await?.is_some())
}

pub(crate) async fn reserve_wiki(
    conn: &DatabaseConnection,
    data_dir: &Path,
    room_id: &str,
) -> Result<WikiReservation, AppCommandError> {
    ensure(conn, data_dir).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    loop {
        reap_wiki_use(conn, room_id).await?;
        let tx = writer(conn).await?;
        let room = active_room(&tx, room_id).await?;
        if let Some(reservation) = reserve_wiki_in(conn, &tx, room).await? {
            tx.commit().await.map_err(DbError::from)?;
            return Ok(reservation);
        }
        tx.rollback().await.map_err(DbError::from)?;
        if tokio::time::Instant::now() >= deadline {
            return Err(command_error(DbError::RoomLockTimeout));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub(super) async fn reserve_wiki_in(
    conn: &DatabaseConnection,
    tx: &DatabaseTransaction,
    room: GroupChatRoom,
) -> Result<Option<WikiReservation>, AppCommandError> {
    let key = wiki_key(&room.id);
    if get_value_conn(tx, &key).await?.is_some() {
        return Ok(None);
    }
    let owner = ExecutionIdentity::capture(std::process::id())?
        .ok_or_else(|| AppCommandError::io_error("Could not identify the host process"))?;
    let usage = RoomUse {
        token: Uuid::new_v4().to_string(),
        binding_rev: room.binding_rev,
        owner,
    };
    let reservation = RoomReservation::record(conn, tx, key, usage).await?;
    Ok(Some(WikiReservation { reservation, room }))
}

#[cfg(test)]
#[path = "authority_tests.rs"]
mod tests;
