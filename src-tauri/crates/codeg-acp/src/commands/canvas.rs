//! The canvas event stream and conversation deletion hook are shared by
//! regular conversation commands and the restartable group-chat cleanup.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::db::error::DbError;
use crate::db::service::canvas_service;
use crate::models::canvas::CanvasNode;
use crate::web::event_bridge::{emit_event, EventEmitter};

/// Serializes each mutation's `commit → broadcast` PAIR. The service's
/// revision lock only orders the commits; without this outer lock two commands
/// could commit as revisions N and N+1 but broadcast in the opposite order,
/// and every client would burn a snapshot refetch on a phantom gap. Outer lock
/// here, inner lock in the service — always acquired in that order, so the
/// pair cannot deadlock, and service fns stay directly callable (funnel,
/// tests) under their own serialization.
pub fn event_order_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Broadcast on every committed canvas mutation, to every window / web client /
/// remote session of this backend.
pub const CANVAS_CHANGED_EVENT: &str = "canvas://changed";

/// One committed mutation. Payloads are full-state and idempotent so every
/// client — including the originator — applies them identically; `revision` is
/// the dense total order (exactly one event per bump).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CanvasChange {
    Upsert {
        node: Box<CanvasNode>,
        revision: i64,
    },
    Moved {
        moves: Vec<CanvasNodeMovePayload>,
        revision: i64,
    },
    Deleted {
        id: i32,
        revision: i64,
    },
    /// A member card dragged out of a region: membership removal (custom
    /// regions only) and pin creation in one transaction, hence one event.
    Detached {
        removed_from: Option<i32>,
        node: Box<CanvasNode>,
        revision: i64,
    },
    /// Conversations collected into a region — a box-selection made into a new
    /// one, a card dragged into an existing one, or two cards dropped onto each
    /// other: the region and the pinned cards it absorbed, in one transaction
    /// and one event. Apply order is delete-then-upsert; both halves are
    /// idempotent.
    Grouped {
        node: Box<CanvasNode>,
        deleted_ids: Vec<i32>,
        revision: i64,
    },
    /// Deletion-funnel cleanup after conversations were removed: pinned nodes
    /// dropped and custom regions scrubbed, as one batch event.
    Pruned {
        deleted_ids: Vec<i32>,
        updated: Vec<CanvasNode>,
        revision: i64,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CanvasNodeMovePayload {
    pub id: i32,
    pub x: f64,
    pub y: f64,
}

/// Deletion-funnel hook, called from `delete_conversation_with_cleanup_core`
/// right next to the tab cleanup (same reasoning: conversation deletion is
/// soft, so no FK cascade ever scrubs the references). Room cleanup propagates
/// errors so the persisted deletion can retry the prune.
#[codeg_macros::boxed_async]
pub async fn cleanup_canvas_for_deleted_conversation(
    emitter: &EventEmitter,
    conn: &sea_orm::DatabaseConnection,
    conversation_id: i32,
    room_id: Option<&str>,
) -> Result<(), DbError> {
    let _order = event_order_lock().lock().await;
    if let Some(outcome) =
        canvas_service::prune_for_conversations(conn, &[conversation_id], room_id).await?
    {
        emit_event(
            emitter,
            CANVAS_CHANGED_EVENT,
            CanvasChange::Pruned {
                deleted_ids: outcome.deleted_ids,
                updated: outcome.updated.into_iter().map(CanvasNode::from).collect(),
                revision: outcome.revision,
            },
        );
    }
    Ok(())
}
