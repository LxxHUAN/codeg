//! Headless runs for `codeg-cli`: one prompt, one turn, owned by the runtime.
//!
//! The CLI is a thin HTTP client. Everything that has to keep working when it
//! goes away — answering permissions by the run's policy, settling the result,
//! waiting for the conversation row to reach its final status before the
//! connection is let go — happens here, in the runtime that runs the agent.

#[cfg(feature = "runtime-core")]
pub mod agent_install;
#[cfg(feature = "runtime-core")]
pub mod automations;
#[cfg(feature = "runtime-core")]
pub mod command_tool;
pub mod discovery;
#[cfg(feature = "runtime-core")]
pub mod events;
pub mod hello;
#[cfg(feature = "runtime-core")]
pub mod http;
#[cfg(feature = "runtime-core")]
pub mod listener;
#[cfg(feature = "runtime-core")]
pub mod output_schema;
pub mod policy;
#[cfg(feature = "runtime-core")]
pub mod service;
#[cfg(feature = "runtime-core")]
pub mod shim;
pub mod wire;
#[cfg(feature = "runtime-core")]
pub mod worktree;

#[cfg(feature = "runtime-core")]
pub use listener::{CliAccess, CliAccessStatus};
#[cfg(feature = "runtime-core")]
pub use output_schema::OutputSchema;
pub use policy::PermissionPolicy;
#[cfg(feature = "runtime-core")]
pub use policy::{CliRunTag, RootSeed};
#[cfg(feature = "runtime-core")]
pub use service::{CliError, CliRunService, SessionOpener};

/// The variable every agent process, and every command it runs through an ACP
/// terminal, gets: the id of the connection it belongs to. A `codeg-cli` run
/// from inside it sends this as its caller, so the runtime — not the caller —
/// decides its depth and its policy ceiling from that connection's record.
pub const CLI_CALLER_ENV: &str = "CODEG_CLI_CALLER";
