use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use crate::app_error::{AppCommandError, AppErrorCode};

pub(crate) fn status_for_app_error_code(code: AppErrorCode) -> StatusCode {
    match code {
        AppErrorCode::InvalidInput | AppErrorCode::AmbiguousMember => StatusCode::BAD_REQUEST,
        AppErrorCode::NotFound => StatusCode::NOT_FOUND,
        AppErrorCode::AlreadyExists
        | AppErrorCode::TurnInProgress
        | AppErrorCode::GroupChatNotSent
        | AppErrorCode::TodoVersionConflict
        | AppErrorCode::GroupChatSessionChanged
        | AppErrorCode::BindingRevConflict
        | AppErrorCode::MentionPolicyRevConflict
        | AppErrorCode::IdempotencyConflict
        | AppErrorCode::RoomRebinding
        | AppErrorCode::RoomTaskOwned
        | AppErrorCode::SessionBusy
        | AppErrorCode::RoomCollecting
        | AppErrorCode::RoomStopping
        | AppErrorCode::WorkspaceLeaseConflict
        | AppErrorCode::UndoConflict
        | AppErrorCode::RoomDeleting => StatusCode::CONFLICT,
        AppErrorCode::RoomLockTimeout => StatusCode::SERVICE_UNAVAILABLE,
        AppErrorCode::PermissionDenied => StatusCode::FORBIDDEN,
        AppErrorCode::ConfigurationMissing
        | AppErrorCode::ConfigurationInvalid
        | AppErrorCode::DependencyMissing
        | AppErrorCode::NotAGitRepository
        | AppErrorCode::AuthenticationFailed
        | AppErrorCode::MentionDisabled
        | AppErrorCode::NotSupportedInTeamMode
        | AppErrorCode::RoomBudgetExhausted
        | AppErrorCode::ParentBudgetExhausted
        | AppErrorCode::BlindIsolationUnavailable
        | AppErrorCode::WorkBuddyDesktopRequired => StatusCode::UNPROCESSABLE_ENTITY,
        AppErrorCode::RateLimited | AppErrorCode::ParentAtCapacity => StatusCode::TOO_MANY_REQUESTS,
        AppErrorCode::NetworkError
        | AppErrorCode::DatabaseError
        | AppErrorCode::IoError
        | AppErrorCode::ExternalCommandFailed
        | AppErrorCode::WindowOperationFailed
        | AppErrorCode::TaskExecutionFailed => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

impl IntoResponse for AppCommandError {
    fn into_response(self) -> Response {
        let status = status_for_app_error_code(self.code);
        (status, Json(self)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegation_admission_errors_use_the_same_ipc_and_http_envelope() {
        use crate::{acp::error::AcpError, db::error::DbError};

        for (error, code, status, retryable) in [
            (
                DbError::WorkspaceLeaseConflict(serde_json::json!({"holder_kind": "foreground"})),
                "workspace_lease_conflict",
                StatusCode::CONFLICT,
                false,
            ),
            (
                DbError::ParentBudgetExhausted,
                "parent_budget_exhausted",
                StatusCode::UNPROCESSABLE_ENTITY,
                false,
            ),
            (
                DbError::ParentAtCapacity,
                "parent_at_capacity",
                StatusCode::TOO_MANY_REQUESTS,
                true,
            ),
        ] {
            let ipc_error = AcpError::from(AppCommandError::from(error));
            assert_eq!(ipc_error.code(), Some(code));
            let ipc = serde_json::to_value(&ipc_error).unwrap();
            assert_eq!(ipc["code"], code);
            assert_eq!(ipc["retryable"], retryable);
            if code == "workspace_lease_conflict" {
                assert_eq!(ipc["data"]["holder_kind"], "foreground");
            }
            let http = ipc_error.command_error().unwrap();
            assert_eq!(serde_json::to_value(&http).unwrap(), ipc);
            assert_eq!(http.into_response().status(), status);
        }
    }

    #[test]
    fn workbuddy_desktop_required_has_the_same_ipc_and_http_error_envelope() {
        let error = crate::acp::error::AcpError::WorkBuddyDesktopRequired;
        let ipc = serde_json::to_value(&error).unwrap();
        assert_eq!(ipc["code"], "workbuddy_desktop_required");
        let http = error.command_error().unwrap();
        assert_eq!(serde_json::to_value(&http).unwrap(), ipc);
        assert_eq!(
            http.into_response().status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[test]
    fn command_authentication_failures_are_not_web_session_unauthorized() {
        assert_eq!(
            status_for_app_error_code(AppErrorCode::AuthenticationFailed),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
}
