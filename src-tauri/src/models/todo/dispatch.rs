use serde::{Deserialize, Serialize};

use crate::models::AgentType;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoDispatchChannel {
    ContinueConversation,
    NewConversation,
    WorkTask,
    Assistant,
}

impl TodoDispatchChannel {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ContinueConversation => "continue_conversation",
            Self::NewConversation => "new_conversation",
            Self::WorkTask => "work_task",
            Self::Assistant => "assistant",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TodoDispatchTarget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<AgentType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assistant_id: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TodoDispatchRequest {
    pub idempotency_key: String,
    pub goal_id: String,
    pub subgoal_id: Option<String>,
    pub expected_write_version: String,
    pub reopen: bool,
    pub channel: TodoDispatchChannel,
    pub target: TodoDispatchTarget,
    pub attachment_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TodoReopenGoalRequest {
    pub goal_id: String,
    pub subgoal_id: Option<String>,
    pub expected_write_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoDispatchStatus {
    Pending,
    Sending,
    Sent,
    Failed,
    DeliveryUnknown,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoDispatchReceipt {
    pub dispatch_id: String,
    pub idempotency_key: String,
    pub goal_id: String,
    pub subgoal_id: Option<String>,
    pub goal_title_snapshot: String,
    pub write_version: String,
    pub channel: TodoDispatchChannel,
    pub target: TodoDispatchTarget,
    pub attachment_ids: Vec<String>,
    pub status: TodoDispatchStatus,
    pub conversation_id: Option<i32>,
    pub work_task_id: Option<i32>,
    pub assistant_message_id: Option<i32>,
    pub room_id: Option<String>,
    pub reason_code: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}
