use crate::model::{Part, ToolCall, Usage, UsageTotals};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Idle,
    Thinking,
    Streaming,
    WaitingTools,
    Stopping,
    Error,
}

impl AgentStatus {
    pub fn label(self) -> &'static str {
        match self {
            AgentStatus::Idle => "idle",
            AgentStatus::Thinking => "thinking",
            AgentStatus::Streaming => "streaming",
            AgentStatus::WaitingTools => "tools",
            AgentStatus::Stopping => "stopping",
            AgentStatus::Error => "error",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnFinishReason {
    Completed,
    Stopped,
    Error,
    Interrupted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEventKind {
    Status {
        status: AgentStatus,
        detail: Option<String>,
    },
    UserMessage {
        parts: Vec<Part>,
        queued: bool,
        pending: usize,
    },
    AssistantDelta {
        text: String,
    },
    ReasoningDelta {
        text: String,
    },
    AssistantMessage {
        text: String,
        reasoning: Option<String>,
        tool_calls: Vec<ToolCall>,
        usage: Usage,
    },
    ToolStarted {
        index: usize,
        call_id: String,
        name: String,
        arguments: Value,
    },
    ToolFinished {
        index: usize,
        call_id: String,
        name: String,
        parts: Vec<Part>,
        is_error: bool,
        duration_ms: u64,
    },
    Queued {
        parts: Vec<Part>,
        pending: usize,
    },
    Usage {
        turn: Usage,
        session: UsageTotals,
    },
    TurnFinished {
        reason: TurnFinishReason,
        usage: Usage,
    },
    Error {
        message: String,
    },
    Note {
        text: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentEvent {
    pub id: u64,
    pub agent_id: String,
    pub session_id: String,
    pub at: i64,
    pub kind: AgentEventKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentInfo {
    pub agent_id: String,
    pub session_id: String,
    pub title: String,
    pub profile: String,
    pub status: AgentStatus,
    pub kind: String,
    pub created_at: i64,
}
