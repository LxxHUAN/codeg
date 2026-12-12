//! Proof, from the agent's side, that one prompt reached it.
//!
//! A sender that must be able to tell — after a crash, a lost connection —
//! whether its prompt went out attaches a [`PromptReceipt`] to it. The
//! connection then calls the receipt's sink twice: right before it writes the
//! `session/prompt` request ([`PromptReceiptSink::attempted`]; refused, the
//! request is not written at all), and when the agent's side confirms that
//! very request ([`PromptReceiptSink::received`]). Neither goes through the
//! event bus, which may drop events when its consumer falls behind.
//!
//! Only what the agent sends back about THIS request counts as received: the
//! response to the request itself, or the agent echoing the prompt back with
//! its operation frame in it. Ordinary turn output does not — updates are
//! routed by session alone, and a late update of the previous turn can land
//! while this one is being waited for.

use std::sync::Arc;

/// File locks held across one synchronous prompt publication.
#[derive(Default)]
pub struct DelegationHandoffGuard {
    pub(crate) _room: Option<std::fs::File>,
    pub(crate) _task: Option<std::fs::File>,
}

/// How the agent's side confirmed a prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptVia {
    /// The agent answered this `session/prompt` request (`PromptResponse`, at
    /// the end of its turn — a cancelled turn's answer included).
    PromptResponse,
    /// The agent rejected this request: it got it, and said no.
    PromptRejected,
    /// The agent echoed the prompt back (`user_message_chunk`) with this
    /// prompt's operation frame in it.
    UserMessageEcho,
}

impl ReceiptVia {
    pub fn as_str(self) -> &'static str {
        match self {
            ReceiptVia::PromptResponse => "prompt_response",
            ReceiptVia::PromptRejected => "prompt_rejected",
            ReceiptVia::UserMessageEcho => "user_message_echo",
        }
    }
}

/// Where a connection reports on a prompt carrying a receipt.
#[async_trait::async_trait]
pub trait PromptReceiptSink: Send + Sync {
    #[allow(private_interfaces)]
    fn timeline_hook(&self) -> Option<&crate::group_chat::timeline::DeliveryHook> {
        None
    }

    async fn room_handoff_fence(
        &self,
    ) -> Result<Option<sea_orm::DatabaseTransaction>, crate::app_error::AppCommandError> {
        Ok(None)
    }

    /// The broker already reserved a workspace lease for this prompt.
    fn holds_delegation_workspace_lease(&self) -> bool {
        false
    }

    /// A delegation holds its admission lock for a synchronous local handoff.
    async fn delegation_handoff(
        &self,
        _child_turn: Option<(i32, String)>,
    ) -> Result<DelegationHandoffGuard, crate::app_error::AppCommandError> {
        Ok(DelegationHandoffGuard::default())
    }

    /// A room receipt also keeps the on-disk send lease alive for reported
    /// background work that outlasts its prompt.
    fn holds_room_send_lease(&self) -> bool {
        false
    }

    /// The request is about to be written to the agent. Persist that before
    /// answering: an `Err` keeps the request from being written, and the
    /// connection ends the turn instead.
    async fn attempted(&self, op_id: &str) -> Result<(), String>;
    /// A local failure proved the request was never published onto the wire.
    async fn not_sent(&self, _op_id: &str, _reason: &str) {}
    /// The agent's side confirmed this request.
    async fn received(&self, op_id: &str, via: ReceiptVia);
}

/// The receipt one prompt carries.
#[derive(Clone)]
pub struct PromptReceipt {
    /// The sender's id for this send; also what the prompt's operation frame
    /// carries (`agent_mentions::render_operation_frame`).
    pub op_id: String,
    pub sink: Arc<dyn PromptReceiptSink>,
    pub(crate) room_source: Option<crate::group_chat::room_run::RoomRunSource>,
    pub(crate) room_run: Option<Arc<crate::group_chat::room_run::RoomRunHandle>>,
}

impl std::fmt::Debug for PromptReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PromptReceipt")
            .field("op_id", &self.op_id)
            .finish_non_exhaustive()
    }
}

impl PromptReceipt {
    /// A delivery receipt outside a group room. Only room admission attaches
    /// a room source and the eventual handle for its run.
    pub fn new(op_id: String, sink: Arc<dyn PromptReceiptSink>) -> Self {
        Self {
            op_id,
            sink,
            room_source: None,
            room_run: None,
        }
    }

    pub async fn attempted(&self) -> Result<(), String> {
        self.sink.attempted(&self.op_id).await
    }

    pub async fn not_sent(&self, reason: &str) {
        self.sink.not_sent(&self.op_id, reason).await
    }

    pub(crate) async fn finish_room_run(&self, reason: &str, final_body: Option<&str>) {
        if let Some(delivery) = self.sink.timeline_hook() {
            delivery.finish(reason, final_body).await;
        }
        if let Some(run) = &self.room_run {
            run.finish(reason).await;
        }
    }

    pub(crate) async fn finish_room_turn(
        &self,
        reason: &'static str,
        body: Option<String>,
        lease: Option<crate::acp::delegation::workspace_lease::ForegroundLease>,
    ) {
        let Some(delivery) = self.sink.timeline_hook() else {
            self.finish_room_run(reason, body.as_deref()).await;
            return;
        };
        if delivery.finish_captured(reason, body).await {
            delivery.release_finalized_lease(lease).await;
        } else {
            let sink = self.sink.clone();
            tokio::spawn(async move {
                sink.timeline_hook()
                    .expect("delivery hook")
                    .retry_captured(lease)
                    .await;
            });
        }
    }

    pub async fn received(&self, via: ReceiptVia) {
        self.sink.received(&self.op_id, via).await
    }
}
