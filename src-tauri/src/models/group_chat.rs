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

mod decimal_revision {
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
