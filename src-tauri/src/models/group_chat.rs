use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupChatMode {
    Group,
    Team,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SingleExecPolicy {
    #[default]
    Hybrid,
    SubAcp,
    InSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupChatWikiLocation {
    ProjectTeamWiki,
    CustomDir,
    #[default]
    Legacy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupMemberSpec {
    pub id: String,
    pub name: String,
    pub role: String,
    pub agent_type: String,
    pub strengths: Vec<String>,
    #[serde(default)]
    pub persona: Option<String>,
    pub prompt_md: Option<String>,
    pub color: String,
    pub short: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatRoom {
    pub id: String,
    pub title: String,
    pub mode: GroupChatMode,
    pub lead: GroupMemberSpec,
    pub members: Vec<GroupMemberSpec>,
    pub folder_id: Option<i32>,
    pub workspace_path: Option<String>,
    #[serde(default, with = "decimal_revision")]
    pub binding_rev: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wiki_workspace_path: Option<String>,
    pub collab_dir: String,
    #[serde(default)]
    pub wiki_location: GroupChatWikiLocation,
    #[serde(default)]
    pub collab_rules: Option<String>,
    pub max_rounds: u8,
    pub single_exec_policy: SingleExecPolicy,
    #[serde(default)]
    pub blind_default: bool,
    pub workbuddy_team_id: Option<String>,
    pub conversation_id: Option<i32>,
    #[serde(default)]
    pub deleting: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) delete_cleanup: Option<GroupChatDeleteCleanup>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GroupChatDeleteCleanup {
    pub operation_id: String,
    pub conversation_id: Option<i32>,
    pub scratch: Option<GroupChatScratchCleanup>,
    pub legacy_collab: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GroupChatScratchCleanup {
    pub folder_id: i32,
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatBinding {
    pub room: GroupChatRoom,
    pub conversation_id: i32,
    pub folder_id: i32,
    pub working_dir: String,
    pub session_id: Option<String>,
    pub first_turn: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatRunControlRequest {
    pub room_id: String,
    pub run_id: String,
    pub generation: String,
    pub request_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatSendRequest {
    pub room_id: String,
    pub client_message_id: String,
    pub text: String,
    #[serde(default)]
    pub mention_member_ids: Vec<String>,
    pub blind: Option<bool>,
    pub expected_binding_rev: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatContinueRequest {
    #[serde(flatten)]
    pub send: GroupChatSendRequest,
    pub previous_run_id: String,
    pub expected_state_rev: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatMentionPolicy {
    pub allow_member_mentions: bool,
    pub max_mentions_per_post: i32,
    pub max_mention_hops: i32,
    pub max_member_triggers_per_round: i32,
    pub max_member_triggers_per_run: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatMentionPolicySnapshot {
    pub state_rev: String,
    pub mention_policy_rev: String,
    pub mention_enable_after_seq: String,
    pub policy: GroupChatMentionPolicy,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatSetMentionPolicyRequest {
    pub room_id: String,
    pub expected_mention_policy_rev: String,
    pub allow_member_mentions: bool,
    pub max_mentions_per_post: Option<i32>,
    pub max_mention_hops: Option<i32>,
    pub max_member_triggers_per_round: Option<i32>,
    pub max_member_triggers_per_run: Option<i32>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatMentionRejection {
    pub target_member_id: Option<String>,
    pub code: String,
    pub http_status: u16,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatMentionRelay {
    pub source_message_id: String,
    pub source_seq: String,
    pub source_member_id: String,
    pub source_member_name: String,
    pub hop_depth: i64,
    pub max_hops: i32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatListMessagesRequest {
    pub room_id: String,
    pub after_seq: Option<String>,
    pub limit: Option<u32>,
    pub known_state_rev: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatSendResult {
    pub message_id: String,
    pub seq: String,
    pub run_id: String,
    pub generation: String,
    pub state_rev: String,
    pub deliveries: Vec<GroupChatDelivery>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatDelivery {
    pub receipt_id: String,
    pub run_id: String,
    pub target_member_id: String,
    pub request_id: String,
    pub status: String,
    pub reason_code: Option<String>,
    pub turn_key: Option<String>,
    pub binding_rev: String,
    pub session_epoch: Option<String>,
    pub context_from_seq: Option<String>,
    pub context_through_seq: Option<String>,
    pub trigger_seq: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mention_source_message_id: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub mention_free_summary: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocking_prompts: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatTimelineMessage {
    pub message_id: String,
    pub room_id: String,
    pub run_id: String,
    pub round_no: String,
    pub seq: String,
    pub visibility: String,
    pub sender_kind: String,
    pub member_id: Option<String>,
    pub sender_snapshot: serde_json::Value,
    pub agent_type: Option<String>,
    pub kind: String,
    pub body_md: String,
    pub mention_member_ids: Vec<String>,
    pub source_conversation_id: Option<i32>,
    pub source_turn_key: Option<String>,
    pub reply_to_seq: Option<String>,
    pub artifact_ref: Option<String>,
    pub task_id: Option<String>,
    pub client_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mention_relay: Option<GroupChatMentionRelay>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mention_rejections: Vec<GroupChatMentionRejection>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mention_deliveries: Vec<GroupChatDelivery>,
    pub created_at: String,
    pub published_at: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatTimelineControl {
    #[serde(flatten)]
    pub round: GroupChatRunStatus,
    pub blind_state: String,
    pub blind_deadline_at: Option<String>,
    pub blind_completed: u64,
    pub blind_total: u64,
    pub deliveries: Vec<GroupChatDelivery>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatTimelinePage {
    pub items: Vec<GroupChatTimelineMessage>,
    pub next_after_seq: String,
    pub has_more: bool,
    pub last_public_seq: String,
    pub state_rev: String,
    pub binding_rev: String,
    pub mention_policy: GroupChatMentionPolicySnapshot,
    pub member_mentions_available: bool,
    pub control_state: Option<GroupChatTimelineControl>,
    pub legacy_history_ref: Option<serde_json::Value>,
    pub shared_directory: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reset_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatRunStatus {
    pub run_id: String,
    pub generation: String,
    pub state_rev: String,
    pub state: GroupChatRunState,
    pub remaining_count: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GroupChatRunState {
    Active,
    Collecting,
    Stopping,
    Completed,
    Stopped,
}

pub(crate) const MENTION_MEMBERS_REMOVED_KEY: &str = "GroupChat.mentionMembersRemoved";

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatPromptContext {
    pub room_id: String,
    pub task_content: String,
    #[serde(default, with = "decimal_revision")]
    pub expected_binding_rev: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention_member_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RebindGroupChatFolderRequest {
    pub room_id: String,
    pub request_id: String,
    #[serde(with = "decimal_revision")]
    pub expected_binding_rev: i64,
    pub target: GroupChatFolderTarget,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatFolderTarget {
    pub folder_id: Option<i32>,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupChatRebindStatus {
    Committed,
    Projected,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RebindGroupChatFolderResponse {
    pub operation_id: String,
    #[serde(with = "decimal_revision")]
    pub binding_rev: i64,
    #[serde(with = "decimal_revision")]
    pub state_rev: i64,
    pub status: GroupChatRebindStatus,
    pub room: GroupChatRoom,
}

pub(crate) mod decimal_revision {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Revision {
        Decimal(String),
        Integer(i64),
    }

    pub fn serialize<S: Serializer>(value: &i64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
        match Revision::deserialize(deserializer)? {
            Revision::Decimal(text) => text.parse().map_err(D::Error::custom),
            Revision::Integer(value) => Ok(value),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupChatSendStatus {
    Queued,
    Attempted,
    Received,
    Rejected,
    NotSent,
    DeliveryUnknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupChatSendReceipt {
    pub conversation_id: i32,
    pub connection_id: String,
    pub status: GroupChatSendStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateGroupChatRoomRequest {
    #[serde(default)]
    pub blind_default: bool,
    pub title: String,
    pub mode: GroupChatMode,
    pub lead: GroupMemberSpec,
    pub members: Vec<GroupMemberSpec>,
    pub folder_id: Option<i32>,
    pub workspace_path: Option<String>,
    #[serde(default)]
    pub custom_wiki_dir: Option<String>,
    #[serde(default)]
    pub collab_rules: Option<String>,
    pub max_rounds: Option<u8>,
    pub single_exec_policy: Option<SingleExecPolicy>,
    pub workbuddy_team_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateGroupChatRoomRequest {
    #[serde(default)]
    pub blind_default: Option<bool>,
    pub title: Option<String>,
    pub max_rounds: Option<u8>,
    pub single_exec_policy: Option<SingleExecPolicy>,
    /// Deserialize old requests so both transports can reject any non-null value.
    #[serde(skip_serializing)]
    pub conversation_id: Option<serde_json::Value>,
    pub lead: Option<GroupMemberSpec>,
    pub members: Option<Vec<GroupMemberSpec>>,
    /// Missing/null leaves the rules unchanged. A blank string restores defaults.
    #[serde(default)]
    pub collab_rules: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkBuddyExpertTeamTemplate {
    pub id: String,
    pub name: String,
    pub description: String,
    pub source: String,
    pub lead: GroupMemberSpec,
    pub members: Vec<GroupMemberSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncGroupTaskRequest {
    pub room_id: String,
    pub user_query: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncGroupTaskResponse {
    pub room_id: String,
    pub collab_dir: String,
    pub task_path: String,
    pub index_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabWikiEntry {
    pub relative_path: String,
    pub folder: String,
    pub kind: String,
    pub size_bytes: u64,
    pub modified_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollabWikiFilePreview {
    pub relative_path: String,
    pub full_path: String,
    pub kind: String,
    pub size_bytes: u64,
    pub truncated: bool,
    pub content: String,
}
