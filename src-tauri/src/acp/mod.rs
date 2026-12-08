#[cfg(feature = "runtime-core")]
pub mod agent_mentions;
#[cfg(feature = "runtime-core")]
pub mod air_contract;
#[cfg(feature = "runtime-core")]
pub mod agent_process;
#[cfg(feature = "runtime-core")]
pub mod agent_session;
#[cfg(feature = "runtime-core")]
pub(crate) mod antigravity_gateway;
#[cfg(feature = "runtime-core")]
pub mod antigravity_login;
#[cfg(feature = "runtime-core")]
pub mod background_watch;
#[cfg(feature = "runtime-core")]
pub mod binary_cache;
#[cfg(feature = "runtime-core")]
pub mod browser_tools;
pub mod chat_authoring;
#[cfg(feature = "runtime-core")]
pub mod claude_model_picker;
#[cfg(feature = "runtime-core")]
pub mod codex_catalog_commit;
#[cfg(feature = "runtime-core")]
pub mod codex_catalog_refresh;
#[cfg(feature = "runtime-core")]
pub mod codex_catalog_source;
#[cfg(feature = "runtime-core")]
pub mod codex_context;
#[cfg(feature = "runtime-core")]
pub mod codex_endpoint_catalog;
#[cfg(feature = "runtime-core")]
pub mod codex_goal;
#[cfg(feature = "runtime-core")]
pub mod codex_model_catalog;
#[cfg(feature = "runtime-core")]
pub mod codex_runtime;
#[cfg(feature = "runtime-core")]
pub mod command_code;
#[cfg(feature = "runtime-core")]
pub mod computer_tools;
#[cfg(feature = "runtime-core")]
pub mod connection;
#[cfg(feature = "runtime-core")]
pub mod cursor_acp_retry_compat;
#[cfg(feature = "runtime-core")]
pub mod cursor_ext;
#[cfg(feature = "runtime-core")]
pub mod custom_registry;
pub mod delegation;
#[cfg(feature = "runtime-core")]
pub mod error;
#[cfg(feature = "runtime-core")]
pub(crate) mod execution_identity;
#[cfg(feature = "runtime-core")]
pub mod event_stream;
#[cfg(feature = "runtime-core")]
pub mod feedback;
#[cfg(feature = "runtime-core")]
pub mod file_system_runtime;
#[cfg(feature = "runtime-core")]
pub mod fork;
#[cfg(feature = "runtime-core")]
pub mod host_tools_policy;
#[cfg(feature = "runtime-core")]
pub mod idle_sweep;
#[cfg(feature = "runtime-core")]
pub mod internal_bus;
#[cfg(feature = "runtime-core")]
pub mod js_text;
#[cfg(feature = "runtime-core")]
pub mod latest_release;
#[cfg(feature = "runtime-core")]
pub mod lifecycle;
#[cfg(feature = "runtime-core")]
pub mod manager;
#[cfg(feature = "runtime-core")]
pub mod minimax_code;
#[cfg(feature = "runtime-core")]
pub mod workbuddy;
#[cfg(feature = "runtime-core")]
pub(crate) mod npm_package;
#[cfg(feature = "runtime-core")]
pub mod one_shot;
#[cfg(feature = "runtime-core")]
pub mod opencode_catalog;
#[cfg(feature = "runtime-core")]
pub(crate) mod opencode_config;
#[cfg(feature = "runtime-core")]
pub(crate) mod opencode_credentials;
#[cfg(feature = "runtime-core")]
pub mod opencode_launch;
#[cfg(feature = "runtime-core")]
pub mod opencode_plugins;
#[cfg(feature = "runtime-core")]
pub(crate) mod opencode_skills;
#[cfg(feature = "runtime-core")]
pub mod plan_approval;
#[cfg(feature = "runtime-core")]
pub mod preflight;
#[cfg(feature = "runtime-core")]
pub mod prompt_hydration;
#[cfg(feature = "runtime-core")]
pub mod prompt_receipt;
#[cfg(feature = "runtime-core")]
pub(crate) mod provider_binding;
#[cfg(feature = "runtime-core")]
pub mod provider_models;
#[cfg(feature = "runtime-core")]
pub mod question;
pub mod question_protocol;
#[cfg(feature = "runtime-core")]
pub(crate) mod qoder;
#[cfg(feature = "runtime-core")]
pub mod registry;
#[cfg(feature = "runtime-core")]
pub mod reply_turn;
#[cfg(feature = "runtime-core")]
pub mod remote_registry;
#[cfg(feature = "runtime-core")]
pub(crate) mod reported_usage;
#[cfg(feature = "runtime-core")]
pub mod result_tool;
#[cfg(feature = "runtime-core")]
pub mod rewind;
#[cfg(feature = "runtime-core")]
pub mod scratch_dir;
#[cfg(feature = "runtime-core")]
pub mod selection;
#[cfg(feature = "runtime-core")]
pub mod service_error;
#[cfg(feature = "runtime-core")]
pub mod session_info;
#[cfg(feature = "runtime-core")]
pub mod session_title;
#[cfg(feature = "runtime-core")]
pub mod session_state;
#[cfg(feature = "runtime-core")]
mod todo_turn_queue;
#[cfg(feature = "runtime-core")]
pub mod stderr_tail;
#[cfg(feature = "runtime-core")]
pub mod terminal_runtime;
#[cfg(feature = "runtime-core")]
pub mod trae;
#[cfg(feature = "runtime-core")]
pub(crate) mod turn_end_hold;
#[cfg(feature = "runtime-core")]
pub mod types;
#[cfg(feature = "runtime-core")]
pub mod work_task_tools;
#[cfg(feature = "runtime-core")]
pub mod zcode;
#[cfg(feature = "runtime-core")]
pub(crate) mod zcode_turn;

#[cfg(feature = "runtime-core")]
pub use idle_sweep::{idle_sweep_task, idle_timeout_from_env, SWEEP_INTERVAL_SECS};
#[cfg(feature = "runtime-core")]
pub use internal_bus::{EventBusMetrics, EventBusMetricsSnapshot, InternalEventBus};
#[cfg(feature = "runtime-core")]
pub use lifecycle::lifecycle_subscriber_task;
#[cfg(feature = "runtime-core")]
pub use session_state::{LiveSessionSnapshot, SessionState};
// Re-export the inner types of LiveSessionSnapshot for downstream consumers; not all are
// directly named in Rust today (they ride along through the snapshot struct), so silence
// dead-import warnings rather than dropping them.
#[allow(unused_imports)]
#[cfg(feature = "runtime-core")]
pub use session_state::{
    LiveContentBlock, LiveMessage, PendingPermissionState, ToolCallOutput, ToolCallState,
    ToolCallStatus, ToolKind, UsageInfo,
};
#[cfg(feature = "runtime-core")]
pub use types::{
    user_blocks_from_prompt, AcpEvent, ConversationConnectionInfo, EventEnvelope, UserMessageBlock,
};

/// The session ids `session_id` carries forward — i.e. earlier sessions of the
/// SAME conversation, whose turns remain readable through `session_id`.
///
/// Feed this to [`crate::db::service::conversation_service::bind_external_id`]
/// so it can tell "this conversation continues under a new agent session" from
/// "an unrelated session landed on this row". The first is routine: when a
/// custom agent has forgotten a session, codeg opens a fresh one and links the
/// transcripts, and both the reader and the generic parser then treat the chain
/// as one conversation. Splitting there would clone the conversation in the
/// sidebar on every restart. The second is codeg#500, where the split is the
/// whole point.
///
/// Empty for agents with native history stores. Custom agents and ZCode
/// use Codeg transcripts and can carry continuation ancestors forward.
#[cfg(feature = "runtime-core")]
pub fn continued_session_ids(agent_type: crate::models::AgentType, session_id: &str) -> Vec<String> {
    if !agent_type.uses_acp_transcript() {
        return Vec::new();
    }
    crate::acp_transcript::continuation_ancestors(registry::registry_id_for(agent_type), session_id)
}
