use std::collections::HashSet;

use super::conversation_ops::{emit_conversation_upsert, parse_error_to_app_error};
use crate::app_error::AppCommandError;
use crate::db::entities::folder::FolderKind;
use crate::db::error::DbError;
use crate::db::service::{
    agent_setting_service, conversation_service, folder_service, tab_service,
};
use crate::models::{AgentType, ConversationDetail, OpenedTab};
use crate::parsers::build_agent_parser;
use crate::web::event_bridge::{
    emit_event, ConversationChange, EventEmitter, TabsChanged, CONVERSATION_CHANGED_EVENT,
    TABS_CHANGED_EVENT,
};

/// One agent session read straight from the agent's own store by its session
/// id — the sub-agent transcript viewer's source.
pub async fn get_conversation_core(
    conn: &sea_orm::DatabaseConnection,
    agent_type: AgentType,
    conversation_id: String,
) -> Result<ConversationDetail, AppCommandError> {
    if crate::group_chat::timeline::native_session_read_blocked(conn, agent_type, &conversation_id)
        .await?
    {
        return Err(AppCommandError::not_found("Conversation not found"));
    }
    let session = conversation_id.clone();
    let env = agent_setting_service::load_agent_env(conn, agent_type).await;
    let mut detail =
        tokio::task::spawn_blocking(move || -> Result<ConversationDetail, AppCommandError> {
            build_agent_parser(agent_type, &env)
                .get_conversation(&conversation_id)
                .map_err(parse_error_to_app_error)
        })
        .await
        .map_err(|e| {
            AppCommandError::task_execution_failed("Failed to load conversation")
                .with_detail(e.to_string())
        })??;
    if crate::group_chat::timeline::native_session_read_blocked(conn, agent_type, &session).await?
        || crate::group_chat::timeline::native_session_read_blocked(
            conn,
            agent_type,
            &detail.summary.id,
        )
        .await?
    {
        return Err(AppCommandError::not_found("Conversation not found"));
    }
    crate::group_chat::timeline::redact_grant_turns(&mut detail.turns);
    Ok(detail)
}

/// Emit a `conversation://changed` Deleted for `conversation_id` so every
/// client removes the row. No re-fetch: the row is already soft-deleted.
pub fn emit_conversation_deleted(emitter: &EventEmitter, conversation_id: i32) {
    codeg_extension::events::emit_backend_event(
        codeg_extension::events::BackendEvent::ConversationChanged {
            conversation_id,
            change: codeg_extension::events::ConversationChangeKind::Deleted,
            status: None,
        },
    );
    emit_event(
        emitter,
        CONVERSATION_CHANGED_EVENT,
        ConversationChange::Deleted {
            id: conversation_id,
        },
    );
}

/// Broadcast a `tabs://changed` snapshot so every client converges its open-tab
/// set. `origin` is the originating client's id (echoed so it can ignore its own
/// change) or the sentinel `"server"` for cascade-originated changes that every
/// client applies.
pub fn emit_tabs_changed(
    emitter: &EventEmitter,
    version: i64,
    tabs: Vec<OpenedTab>,
    origin: String,
) {
    emit_event(
        emitter,
        TABS_CHANGED_EVENT,
        TabsChanged {
            version,
            origin,
            tabs,
        },
    );
}

/// Invalidate any open tabs pointing at a just-deleted conversation. Conversation
/// deletion is a SOFT delete, so the FK CASCADE never removes the tab row — we do
/// it explicitly. The tab version is ALWAYS advanced as a barrier (so a
/// concurrent stale save can't re-add a tab for the deleted conversation), but we
/// only broadcast when a persisted tab actually changed — a zero-row deletion
/// needs no broadcast (an in-flight saver reconciles via its rejected CAS). Lives
/// at the wrapper layer (not in `delete_conversation_core`) so internal/test
/// callers don't fire tab events.
pub async fn cleanup_tabs_for_deleted_conversation(
    emitter: &EventEmitter,
    conn: &sea_orm::DatabaseConnection,
    conversation_id: i32,
    room_id: Option<&str>,
) -> Result<(), crate::db::error::DbError> {
    let inv =
        tab_service::delete_conversation_tabs_and_bump(conn, conversation_id, room_id).await?;
    if let Some(tabs) = inv.emit {
        emit_tabs_changed(emitter, inv.version, tabs, "server".to_string());
    }
    Ok(())
}

/// How long a scratch dir must have sat untouched before the GC may reclaim it.
/// Spares a directory that an in-flight chat draft in another window just minted
/// (it has no conversation row yet, so it would otherwise look orphaned).
const CHAT_SCRATCH_STALE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Layout-invariant key for a chat scratch dir: its trailing `(<date>, <uuid>)`
/// path components. The GC matches live dirs by this tail rather than the full
/// path string, so a different *spelling* of the same data_dir (e.g. a symlinked
/// vs canonical `CODEG_DATA_DIR` naming the same storage) still matches — a live
/// dir must never be misclassified as an orphan and deleted. `<uuid>` is a v4
/// UUID (globally unique), so the tail is collision-free in practice. Returns
/// `None` if the path lacks a leaf or parent component.
fn chat_dir_key(path: &std::path::Path) -> Option<(String, String)> {
    let uuid = path.file_name()?.to_string_lossy().to_string();
    let date = path.parent()?.file_name()?.to_string_lossy().to_string();
    // Scratch date and UUID components are ASCII, including on Windows.
    #[cfg(windows)]
    let (date, uuid) = (date.to_ascii_lowercase(), uuid.to_ascii_lowercase());
    Some((date, uuid))
}

async fn chat_dir_references(
    conn: &impl sea_orm::ConnectionTrait,
) -> Result<HashSet<(String, String)>, AppCommandError> {
    use sea_orm::{DbBackend, Statement};

    let rows = conn.query_all_raw(Statement::from_string(DbBackend::Sqlite,
        "WITH linked_conversation(id) AS (
             SELECT conversation_id FROM todo_goal_conversation
             UNION SELECT conversation_id FROM todo_dispatch_receipt WHERE conversation_id IS NOT NULL
             UNION SELECT c.id FROM conversation c JOIN group_chat_room_state r
                 ON r.room_id = c.group_room_id WHERE r.lifecycle IN ('active','rebinding','deleting')
         )
         SELECT path FROM folder WHERE (kind = 'chat' AND deleted_at IS NULL)
            OR id IN (SELECT folder_id FROM todo_goal WHERE folder_id IS NOT NULL)
            OR id IN (SELECT owner_folder_id FROM todo_conversation_state WHERE owner_folder_id IS NOT NULL)
            OR id IN (SELECT folder_id FROM todo_dispatch WHERE folder_id IS NOT NULL)
            OR id IN (SELECT folder_id FROM group_chat_room_state WHERE lifecycle IN ('active','rebinding','deleting'))
            OR id IN (SELECT c.folder_id FROM conversation c JOIN linked_conversation l ON l.id = c.id)
         UNION SELECT origin_cwd FROM conversation WHERE origin_cwd IS NOT NULL AND (
             deleted_at IS NULL OR id IN (SELECT id FROM linked_conversation))
         UNION SELECT workspace_path FROM group_chat_room_state WHERE workspace_path IS NOT NULL
             AND lifecycle IN ('active','rebinding','deleting')
         UNION SELECT wiki_workspace_path FROM group_chat_room_state WHERE wiki_workspace_path IS NOT NULL
             AND lifecycle IN ('active','rebinding','deleting')
         UNION SELECT md_sync_path FROM todo_goal WHERE md_sync_path IS NOT NULL
         UNION SELECT original_path FROM todo_attachment
         UNION SELECT stored_path FROM todo_attachment WHERE stored_path IS NOT NULL"
    )).await.map_err(DbError::from)?;
    let mut keys = HashSet::new();
    for row in rows {
        let path: String = row.try_get("", "path").map_err(DbError::from)?;
        // An attachment or Markdown path may be nested in the workspace.
        let path = std::path::Path::new(&path);
        keys.extend(path.ancestors().filter_map(chat_dir_key));
        if let Ok(resolved) = crate::group_chat::normalized_existing_prefix(path) {
            keys.extend(resolved.ancestors().filter_map(chat_dir_key));
        }
    }
    Ok(keys)
}

/// Reclaim orphaned chat scratch directories under
/// `<data_dir>/chat-sessions/<date>/<uuid>/`. A chat draft eagerly mints a
/// scratch dir (see [`super::conversation_ops::create_chat_dir_core`]) the moment "no-folder mode" is
/// picked, *before* any DB row exists; quitting before the first send — or
/// deleting a chat conversation, which intentionally leaves the dir on disk —
/// orphans it forever. This startup sweep removes the leak.
///
/// A `<uuid>` dir is reclaimed iff it is NOT bound to a live chat folder, is NOT
/// the `origin_cwd` of a live conversation (a chat moved into a project), AND it
/// is older than [`CHAT_SCRATCH_STALE`]. "Live" excludes both pre-send drafts
/// (no row) and post-delete dirs (soft-deleted row), so both are reclaimed while
/// bound chats are spared. Returns the number of `<uuid>` dirs removed. Never
/// fatal: every filesystem error is logged and skipped.
pub async fn gc_orphan_chat_dirs_core(
    conn: &sea_orm::DatabaseConnection,
    data_dir: &std::path::Path,
) -> Result<usize, AppCommandError> {
    gc_orphan_chat_dirs_core_with_threshold(conn, data_dir, CHAT_SCRATCH_STALE).await
}

/// [`gc_orphan_chat_dirs_core`] with the staleness threshold injected, for tests.
/// A zero `stale` forces every dir to count as stale (deterministic, independent
/// of clock/mtime resolution); the production entry point always passes
/// [`CHAT_SCRATCH_STALE`].
pub async fn gc_orphan_chat_dirs_core_with_threshold(
    conn: &sea_orm::DatabaseConnection,
    data_dir: &std::path::Path,
    stale: std::time::Duration,
) -> Result<usize, AppCommandError> {
    let root = data_dir.join("chat-sessions");
    if !root.is_dir() {
        return Ok(0);
    }

    // Dirs bound to a live chat conversation, keyed by their layout-invariant
    // `(<date>, <uuid>)` tail (see `chat_dir_key`) rather than the full path
    // string. This survives a data_dir spelled differently across runs (e.g. a
    // symlinked vs canonical `CODEG_DATA_DIR` pointing at the same storage),
    // which a full-string compare would miss. Keep both the stored path and its
    // resolved prefix so references to symlinks and their targets both survive.
    //
    // Also kept: every dir a live conversation remembers as its `origin_cwd`. A
    // chat conversation moved into a project leaves its hidden folder behind
    // (retired), but its session — and whatever the agent wrote while it was a
    // chat — is still in that scratch dir; it goes when the conversation does.
    // Same tail matching, so an unrelated `origin_cwd` (a removed worktree) can
    // only ever cause a missed deletion.
    let live = chat_dir_references(conn).await?;
    let canonical_root = root.canonicalize().map_err(AppCommandError::io)?;
    if canonical_root
        != data_dir
            .canonicalize()
            .map_err(AppCommandError::io)?
            .join("chat-sessions")
    {
        return Ok(0);
    }

    let now = std::time::SystemTime::now();
    let mut removed = 0usize;

    let date_dirs = match std::fs::read_dir(&root) {
        Ok(rd) => rd,
        Err(err) => {
            tracing::error!(target: "codeg_lib::commands::conversations",
                "[conversations] chat-dir GC: read {} failed: {err}",
                root.display()
            );
            return Ok(0);
        }
    };

    for date_entry in date_dirs.filter_map(Result::ok) {
        let date_path = date_entry.path();
        if !date_entry.file_type().is_ok_and(|kind| kind.is_dir())
            || !date_path
                .canonicalize()
                .is_ok_and(|path| path.parent() == Some(canonical_root.as_path()))
        {
            continue;
        }
        let uuid_dirs = match std::fs::read_dir(&date_path) {
            Ok(rd) => rd,
            Err(err) => {
                tracing::error!(target: "codeg_lib::commands::conversations",
                    "[conversations] chat-dir GC: read {} failed: {err}",
                    date_path.display()
                );
                continue;
            }
        };
        for uuid_entry in uuid_dirs.filter_map(Result::ok) {
            let uuid_path = uuid_entry.path();
            if !uuid_entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            // Match by the layout-invariant `(<date>, <uuid>)` tail, not the full
            // path — see the `live` set above.
            let Some(key) = chat_dir_key(&uuid_path) else {
                continue;
            };
            if live.contains(&key) {
                continue;
            }
            // Old enough to reclaim? Unknown age (mtime unreadable / in the
            // future) → treat as fresh and spare it (a GC should leak before it
            // deletes something possibly in use). A zero threshold short-circuits
            // to "always stale" so tests don't race the filesystem clock.
            let stale_enough = stale.is_zero()
                || uuid_path
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| now.duration_since(m).ok())
                    .is_some_and(|age| age >= stale);
            if !stale_enough {
                continue;
            }
            if !uuid_path.canonicalize().is_ok_and(|path| {
                path.parent().and_then(std::path::Path::parent) == Some(canonical_root.as_path())
                    && chat_dir_key(&path).as_ref() == Some(&key)
            }) {
                continue;
            }
            // Serialize deletion with linkage writes from peer runtimes.
            let tx = crate::db::service::folder_service::begin_chat_dir_write(conn).await?;
            if chat_dir_references(&tx).await?.contains(&key) {
                continue;
            }
            match std::fs::remove_dir_all(&uuid_path) {
                Ok(()) => removed += 1,
                Err(err) => tracing::error!(target: "codeg_lib::commands::conversations",
                    "[conversations] chat-dir GC: remove {} failed: {err}",
                    uuid_path.display()
                ),
            }
            tx.commit().await.map_err(DbError::from)?;
        }
        // Best-effort: drop the date bucket if it is now empty (`remove_dir` only
        // succeeds on an empty dir, so this never touches a bucket with survivors).
        let _ = std::fs::remove_dir(&date_path);
    }

    Ok(removed)
}

pub async fn delete_conversation_core(
    conn: &sea_orm::DatabaseConnection,
    conversation_id: i32,
) -> Result<(), AppCommandError> {
    conversation_service::soft_delete(conn, conversation_id)
        .await
        .map_err(AppCommandError::from)
}

/// Retire a hidden chat folder that no live conversation uses any more: when a
/// chat conversation is deleted, or moved into a project, its dedicated folder
/// is soft-deleted too so it stops counting toward `list_all`'s active folder
/// scope. Only once it backs no remaining conversation — a fork of the chat
/// leaves a sibling in the same folder. Folders that are not chat folders are
/// left alone. The per-conversation scratch dir on disk is intentionally left
/// in place (symmetric with conversation soft-delete keeping session files);
/// the startup GC reclaims it once nothing references it — see
/// [`gc_orphan_chat_dirs_core`]. Best effort: failures are logged, never
/// propagated. `folder_id` must be captured BEFORE the conversation leaves it.
pub async fn retire_chat_folder_if_unused(conn: &sea_orm::DatabaseConnection, folder_id: i32) {
    match folder_service::get_folder_by_id(conn, folder_id).await {
        Ok(Some(folder)) if folder.kind == FolderKind::Chat => {
            // Only retire the hidden folder once it backs no remaining
            // (non-deleted) conversations, so deleting one chat conversation can
            // never hide another that happens to share the folder — its ask
            // conversations included. The check and the soft-delete are one
            // statement, so an ask created there concurrently can't slip in
            // between them (see `conversation_service::create_ask`).
            if let Err(e) = folder_service::retire_folder_if_unused(conn, folder.id).await {
                tracing::error!(target: "codeg_lib::commands::conversations",
                    "[conversations] chat folder cleanup failed (folder {folder_id}): {e}"
                );
            }
        }
        Ok(_) => {}
        Err(e) => {
            tracing::error!(target: "codeg_lib::commands::conversations", "[conversations] chat folder lookup failed (folder {folder_id}): {e}")
        }
    }
}

/// Full conversation-delete orchestration shared by the Tauri command and the web
/// handler: capture the backing folder BEFORE the soft-delete (so a hidden chat
/// folder can be retired afterward), soft-delete, end the agent working on the
/// conversation, broadcast the deletion, then run the tab + chat-folder cleanups.
/// The thin `delete_conversation_core` primitive stays event-free for
/// internal/test callers, so the orchestration lives here.
pub async fn delete_conversation_with_cleanup_core(
    emitter: &EventEmitter,
    conn: &sea_orm::DatabaseConnection,
    manager: &crate::acp::manager::ConnectionManager,
    data_dir: &std::path::Path,
    conversation_id: i32,
) -> Result<(), AppCommandError> {
    // Capture the backing folder AND parent before the soft-delete: a hidden
    // chat folder is retired afterward, and a deleted delegation child must
    // re-broadcast its parent so the parent's child_count (hence its chevron)
    // converges from the DB aggregate.
    let pre = conversation_service::get_by_id(conn, conversation_id)
        .await
        .ok();
    let folder_id = pre.as_ref().map(|c| c.folder_id);
    let parent_id = pre.as_ref().and_then(|c| c.parent_id);
    delete_conversation_core(conn, conversation_id).await?;
    // Deleting is the explicit stop. Closing the conversation's tabs (the
    // cleanups below, and every client's own close) does not stop anything
    // that still has work in flight, so without this a background task or a
    // Remote Control session would run on for a conversation nobody can open.
    manager.disconnect_by_conversation_id(conversation_id).await;
    emit_conversation_deleted(emitter, conversation_id);
    // A removed delegation child drops its parent's child_count (→ 0 hides the
    // chevron). Re-emit the parent from the authoritative aggregate so every
    // client converges — symmetric with the create-time parent re-emit.
    if let Some(parent_id) = parent_id {
        emit_conversation_upsert(emitter, conn, parent_id).await;
    }
    if let Err(error) =
        cleanup_tabs_for_deleted_conversation(emitter, conn, conversation_id, None).await
    {
        tracing::error!(target: "codeg_lib::commands::conversations", conversation_id, %error, "Conversation tab cleanup failed");
    }
    // Canvas references (pinned cards, custom-region memberships) survive the
    // soft delete for the same reason tabs do — no FK cascade ever fires — so
    // they get the same explicit scrub, at the same funnel.
    if let Err(error) = crate::commands::canvas::cleanup_canvas_for_deleted_conversation(
        emitter,
        conn,
        conversation_id,
        None,
    )
    .await
    {
        tracing::error!(target: "codeg_lib::commands::conversations", conversation_id, %error, "Conversation Canvas cleanup failed");
    }
    if let Some(folder_id) = folder_id {
        retire_chat_folder_if_unused(conn, folder_id).await;
    }
    if pre.is_some_and(|summary| summary.sidebar_hidden) {
        if let Err(error) = crate::group_chat::authority::project(conn, data_dir, false).await {
            tracing::warn!(target: "codeg_lib::commands::conversations", conversation_id, %error, "Group chat projection after conversation deletion is pending");
        }
    }
    Ok(())
}
