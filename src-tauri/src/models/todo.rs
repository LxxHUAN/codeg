use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub mod dispatch;

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoGoalDetail {
    pub id: String,
    pub title: String,
    pub description_md: String,
    pub subgoals_md: String,
    #[serde(default)] pub subgoals: Vec<TodoSubgoalIdentity>,
    pub status: String,
    #[serde(default)] pub origin: String,
    #[serde(default)] pub locked_fields: Vec<String>,
    #[serde(default)] pub rev: i32,
    #[serde(default)] pub write_version: i64,
    #[serde(default)] pub write_version_decimal: String,
    #[serde(default)] pub linked_conversation_ids: Vec<i32>,
    pub priority: String,
    pub folder_id: Option<i32>,
    pub folder_name: Option<String>,
    pub color: String,
    pub due_date: Option<String>,
    pub pinned: bool,
    pub tags: Vec<String>,
    pub md_sync_enabled: bool,
    pub md_sync_path: Option<String>,
    pub md_last_synced_at: Option<DateTime<Utc>>,
    pub sort_order: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub attachments: Vec<TodoAttachmentInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoSubgoalIdentity {
    pub id: String,
    pub ordinal: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoAttachmentInfo {
    pub id: String,
    pub goal_id: String,
    pub kind: String,
    pub storage_mode: String,
    pub display_name: String,
    pub original_path: String,
    pub stored_path: Option<String>,
    pub size_bytes: Option<i64>,
    pub include_in_dispatch: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoAttachmentTreeNode {
    pub name: String,
    pub relative_path: String,
    pub full_path: String,
    pub kind: String,
    pub size_bytes: Option<u64>,
    pub children: Vec<Self>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoAttachmentPreview {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub content: Option<String>,
    pub data_url: Option<String>,
    pub size_bytes: Option<u64>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTodoGoalRequest {
    pub title: String,
    #[serde(default)] pub description_md: String,
    #[serde(default)] pub subgoals_md: String,
    #[serde(default)] pub status: Option<String>,
    #[serde(default)] pub priority: Option<String>,
    #[serde(default)] pub folder_id: Option<i32>,
    #[serde(default)] pub color: Option<String>,
    #[serde(default)] pub due_date: Option<String>,
    #[serde(default)] pub pinned: bool,
    #[serde(default)] pub tags: Vec<String>,
    #[serde(default)] pub md_sync_enabled: bool,
    #[serde(default)] pub md_sync_path: Option<String>,
    #[serde(default)] pub sort_order: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateTodoGoalRequest {
    pub expected_version: Option<i64>,
    pub title: Option<String>,
    pub description_md: Option<String>,
    pub subgoals_md: Option<String>,
    pub subgoal_identities: Option<Vec<TodoSubgoalIdentity>>,
    pub status: Option<String>,
    pub priority: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub folder_id: Option<Option<i32>>,
    pub color: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub due_date: Option<Option<String>>,
    pub pinned: Option<bool>,
    pub tags: Option<Vec<String>>,
    pub md_sync_enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub md_sync_path: Option<Option<String>>,
    pub sort_order: Option<i32>,
    #[serde(default)] pub locked_fields: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoTurnEventListQuery {
    #[serde(default)] pub before_created_at: Option<DateTime<Utc>>,
    #[serde(default)] pub before_id: Option<String>,
    #[serde(default)] pub goal_id: Option<String>,
    #[serde(default)] pub limit: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoGoalListQuery {
    #[serde(default)] pub conversation_id: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoGoalSummary {
    pub id: String,
    pub title: String,
    pub description_md: String,
    pub subgoals_md: String,
    pub status: String,
    pub folder_id: Option<i32>,
    #[serde(default)] pub origin: String,
    #[serde(default)] pub locked_fields: Vec<String>,
    #[serde(default)] pub rev: i32,
    #[serde(default)] pub write_version: i64,
    #[serde(default)] pub linked_conversation_ids: Vec<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoTurnOpSummary {
    pub op: String,
    pub goal_id: Option<String>,
    pub goal_title: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoConversationTurnEventItem {
    pub id: String,
    pub conversation_id: i32,
    #[serde(default)] pub conversation_title: Option<String>,
    pub turn_key: String,
    pub goal_id: Option<String>,
    pub goal_title: Option<String>,
    pub relation: String,
    pub source: String,
    pub summary: String,
    pub ops: Vec<TodoTurnOpSummary>,
    pub skipped_locked: Vec<String>,
    #[serde(default)] pub omitted_count: i32,
    pub reverted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    #[serde(default = "legacy_audit_version")]
    pub schema_version: i32,
    #[serde(default)]
    pub before_snapshot: Option<TodoAuditSnapshot>,
    #[serde(default)]
    pub after_snapshot: Option<TodoAuditSnapshot>,
    #[serde(default)]
    pub context_omitted: Option<TodoAuditOmission>,
    #[serde(default)]
    pub skipped_locked_preview: Vec<TodoLockedFieldPreview>,
    #[serde(default)]
    pub source_turn_key: Option<String>,
    #[serde(default)]
    pub review_state: TodoReviewState,
    #[serde(default)]
    pub reviewed_at: Option<String>,
    #[serde(default)]
    pub reviewed_by: Option<String>,
    #[serde(default)]
    pub review_signature: Option<String>,
    #[serde(default)]
    pub signature: String,
    #[serde(default)]
    pub goal_id_snapshot: Option<String>,
    #[serde(default)]
    pub folder_id: Option<i32>,
    #[serde(default)]
    pub folder_name: Option<String>,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub risk_flags: Vec<TodoAuditRisk>,
}

fn legacy_audit_version() -> i32 {
    1
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoAuditGoalSnapshot {
    pub id: String,
    pub title: String,
    pub description_md: String,
    pub subgoals_md: String,
    pub status: String,
    pub locked_fields: Vec<String>,
    pub priority: Option<String>,
    pub folder_id: Option<i32>,
    #[serde(default)]
    pub linked_conversation_ids: Vec<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<TodoAuditGoalDetails>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoAuditGoalDetails {
    pub origin: String,
    pub rev: i32,
    pub write_version: i64,
    pub color: String,
    pub due_date: Option<String>,
    pub pinned: bool,
    pub tags: Vec<String>,
    pub md_sync_enabled: bool,
    pub md_sync_path: Option<String>,
    pub md_last_synced_at: Option<DateTime<Utc>>,
    pub sort_order: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub subgoals: Vec<TodoSubgoalIdentity>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoAuditSnapshot {
    pub active_goal_id: Option<String>,
    pub goals: Vec<TodoAuditGoalSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created_goal_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoAuditOmission {
    pub reason: String,
    pub count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoLockedFieldPreview {
    pub goal_id: String,
    pub field: String,
    pub value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoAuditRisk {
    CompletedOrReopened,
    SwitchedPrimaryGoal,
    PossibleWrongProject,
    LockedSkipped,
    VersionConflictOrOmitted,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoReviewState {
    #[default]
    Pending,
    Reviewed,
    Dismissed,
}

impl TodoReviewState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Reviewed => "reviewed",
            Self::Dismissed => "dismissed",
        }
    }

    pub(crate) fn from_stored(value: &str) -> Self {
        match value {
            "reviewed" => Self::Reviewed,
            "dismissed" => Self::Dismissed,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoReviewTurnEventsRequest {
    pub items: Vec<TodoReviewTurnEvent>,
    #[serde(default)]
    pub pending_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoReviewTurnEvent {
    pub event_id: String,
    pub signature: String,
    pub state: TodoReviewState,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoReviewTurnEventsResult {
    pub updated: Vec<String>,
    pub skipped: Vec<TodoReviewTurnEventSkip>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoReviewTurnEventSkip {
    pub event_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoGoalTombstone {
    pub goal_id: String,
    pub folder_id: Option<i32>,
    pub title: String,
    pub status: String,
    pub snapshot: TodoAuditGoalSnapshot,
    pub deleted_at: String,
    pub expires_at: String,
    pub deleted_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TodoGoalTombstoneResult {
    Available { tombstone: Box<TodoGoalTombstone> },
    Expired,
    NotFound,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoConversationContext {
    pub conversation_id: i32,
    pub eligible: bool,
    pub tracking_enabled: bool,
    pub active_goal_id: Option<String>,
    pub linked_goals: Vec<TodoGoalSummary>,
    pub recent_events: Vec<TodoConversationTurnEventItem>,
    #[serde(default)]
    pub policy: TodoConversationPolicy,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoTrackingPolicy {
    Inherit,
    Track,
    #[default]
    Off,
}

impl TodoTrackingPolicy {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Track => "track",
            Self::Off => "off",
        }
    }

    pub(crate) fn from_tracking(tracking: bool) -> Self {
        if tracking { Self::Track } else { Self::Off }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoPolicyEffect {
    Sync,
    Suggest,
    Reference,
    #[default]
    Off,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoConversationPolicy {
    pub enabled: bool,
    pub mode: TodoTrackingPolicy,
    pub origin: String,
    pub owner_folder_id: Option<i32>,
    pub owner_source: crate::db::service::todo_ownership::TodoOwnerSource,
    pub active_goal_id: Option<String>,
    pub effect: TodoPolicyEffect,
    pub can_track: bool,
    pub can_add_message: bool,
}

impl Default for TodoConversationPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: TodoTrackingPolicy::Off,
            origin: "default".into(),
            owner_folder_id: None,
            owner_source: crate::db::service::todo_ownership::TodoOwnerSource::UnassignedBucket,
            active_goal_id: None,
            effect: TodoPolicyEffect::Off,
            can_track: false,
            can_add_message: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct TodoPolicyV2Settings {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetTodoRoomPolicyRequest {
    pub room_id: String,
    pub mode: TodoTrackingPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_double_option")]
    pub goal_id: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoSuggestion {
    pub id: String,
    pub conversation_id: i32,
    pub room_id: String,
    pub member_id: String,
    pub turn_key: String,
    pub goal_id: Option<String>,
    pub relation: String,
    pub summary: String,
    pub status: String,
    pub created_at: String,
    pub resolved_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssignTodoGoalsRequest {
    pub goal_ids: Vec<String>,
    pub folder_id: i32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddTodoMessageRequest {
    pub conversation_id: Option<i32>,
    pub room_id: Option<String>,
    pub message_id: Option<String>,
    pub assistant_id: Option<i32>,
    pub personal_row_id: Option<i32>,
    pub title: Option<String>,
    pub text: Option<String>,
    pub folder_id: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateConversationTodoStateRequest {
    pub conversation_id: i32,
    pub tracking_enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub active_goal_id: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkConversationGoalRequest {
    pub conversation_id: i32,
    pub goal_id: String,
    pub set_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnlinkConversationGoalRequest { pub conversation_id: i32, pub goal_id: String }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoConversationTurnEventRequest { pub event_id: String }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RebindConversationTurnEventRequest { pub event_id: String, pub target_goal_id: String }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoConversationSyncEventPayload {
    pub conversation_id: i32,
    pub active_goal_id: Option<String>,
    pub event_id: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddTodoAttachmentPathsRequest {
    pub paths: Vec<String>,
    pub storage_mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoUploadFile {
    pub relative_path: String,
    pub content_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadTodoAttachmentsRequest {
    pub files: Vec<TodoUploadFile>,
    pub root_folder_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateTodoAttachmentRequest {
    pub expected_version: Option<i64>,
    pub storage_mode: Option<String>,
    pub display_name: Option<String>,
    pub include_in_dispatch: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadTodoAttachmentPreviewRequest {
    pub attachment_id: String,
    pub relative_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportTodoMarkdownRequest {
    pub markdown: String,
    pub folder_id: Option<i32>,
    pub md_sync_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_write_version: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncTodoMarkdownRequest {
    pub md_sync_path: Option<String>,
    pub expected_version: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::{TodoConversationSyncEventPayload, UpdateTodoGoalRequest};

    #[test]
    fn sync_event_payload_uses_camel_case_keys() {
        let value = serde_json::to_value(&TodoConversationSyncEventPayload {
            conversation_id: 7,
            active_goal_id: Some("goal".into()),
            event_id: Some("event".into()),
            reason: Some("changed".into()),
        }).unwrap();
        assert_eq!(value["conversationId"], 7);
        assert_eq!(value["activeGoalId"], "goal");
        assert_eq!(value["eventId"], "event");
        assert_eq!(value["reason"], "changed");
        assert!(value.get("conversation_id").is_none());
    }

    #[test]
    fn update_goal_distinguishes_absent_null_and_value() {
        let absent: UpdateTodoGoalRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(absent.folder_id, None);
        assert_eq!(absent.due_date, None);
        assert_eq!(absent.md_sync_path, None);

        let cleared: UpdateTodoGoalRequest = serde_json::from_str(
            r#"{"folderId": null, "dueDate": null, "mdSyncPath": null}"#,
        ).unwrap();
        assert_eq!(cleared.folder_id, Some(None));
        assert_eq!(cleared.due_date, Some(None));
        assert_eq!(cleared.md_sync_path, Some(None));

        let set: UpdateTodoGoalRequest = serde_json::from_str(
            r#"{"folderId": 42, "dueDate": "2026-12-01", "mdSyncPath": "C:/tmp/a.md"}"#,
        ).unwrap();
        assert_eq!(set.folder_id, Some(Some(42)));
        assert_eq!(set.due_date, Some(Some("2026-12-01".to_owned())));
        assert_eq!(set.md_sync_path, Some(Some("C:/tmp/a.md".to_owned())));
    }
}
