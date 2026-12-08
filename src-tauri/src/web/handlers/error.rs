use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};

use crate::app_error::{AppCommandError, AppErrorCode};

fn status_for_app_error_code(code: AppErrorCode) -> StatusCode {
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
