// Shared error codes for the host and its lightweight MCP protocol.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppErrorCode {
    InvalidInput,
    AmbiguousMember,
    ConfigurationMissing,
    ConfigurationInvalid,
    NotFound,
    NotAGitRepository,
    AlreadyExists,
    PermissionDenied,
    DependencyMissing,
    NetworkError,
    AuthenticationFailed,
    DatabaseError,
    IoError,
    ExternalCommandFailed,
    WindowOperationFailed,
    TaskExecutionFailed,
    /// A prompt was rejected because a turn is already in flight on the
    /// connection (a second, concurrent send). Maps to HTTP 409 — an expected,
    /// recoverable condition in multi-client co-control, not a server fault.
    TurnInProgress,
    /// The structured group prompt failed before its ACP command was queued.
    GroupChatNotSent,
    /// The room's conversation is already using a different ACP session.
    GroupChatSessionChanged,
    BindingRevConflict,
    MentionPolicyRevConflict,
    IdempotencyConflict,
    RoomRebinding,
    RoomTaskOwned,
    SessionBusy,
    RoomCollecting,
    RoomStopping,
    RoomDeleting,
    WorkspaceLeaseConflict,
    UndoConflict,
    RoomLockTimeout,
    MentionDisabled,
    NotSupportedInTeamMode,
    RoomBudgetExhausted,
    ParentBudgetExhausted,
    BlindIsolationUnavailable,
    RateLimited,
    ParentAtCapacity,
    TodoVersionConflict,
    #[serde(rename = "workbuddy_desktop_required")]
    WorkBuddyDesktopRequired,
}
