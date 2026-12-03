use crate::config::Protocol;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    Text {
        text: String,
    },
    Image {
        attachment_id: String,
        mime: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    File {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime: Option<String>,
    },
}

impl Part {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Part::Text { text } => Some(text),
            _ => None,
        }
    }

    pub fn is_image(&self) -> bool {
        matches!(self, Part::Image { .. })
    }

    pub fn summary(&self) -> String {
        match self {
            Part::Text { text } => text.clone(),
            Part::Image { name, mime, .. } => {
                format!("[图片 {} {}]", name.as_deref().unwrap_or("image"), mime)
            }
            Part::File { path, .. } => format!("[文件 {path}]"),
        }
    }
}

pub fn parts_text(parts: &[Part]) -> String {
    let mut out = String::new();
    for part in parts {
        match part {
            Part::Text { text } => out.push_str(text),
            Part::Image { name, mime, .. } => out.push_str(&format!(
                "[图片 {} {}]",
                name.as_deref().unwrap_or("image"),
                mime
            )),
            Part::File { path, .. } => out.push_str(&format!("[文件 {path}]")),
        }
    }
    out
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_arguments: Option<String>,
}

impl ToolCall {
    pub fn arguments_description(&self) -> String {
        match &self.arguments {
            Value::Null => self.raw_arguments.clone().unwrap_or_default(),
            other => other.to_string(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub reported: bool,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cached_tokens += other.cached_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
        self.reasoning_tokens += other.reasoning_tokens;
        self.total_tokens += other.total_tokens;
        self.reported |= other.reported;
    }

    pub fn cache_hit_rate(&self) -> Option<f64> {
        if !self.reported || self.input_tokens == 0 {
            return None;
        }
        Some(self.cached_tokens as f64 / self.input_tokens as f64)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageTotals {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub total_tokens: u64,
    pub requests: u64,
    pub reported_requests: u64,
}

impl UsageTotals {
    pub fn add(&mut self, usage: &Usage) {
        self.input_tokens += usage.input_tokens;
        self.output_tokens += usage.output_tokens;
        self.cached_tokens += usage.cached_tokens;
        self.cache_write_tokens += usage.cache_write_tokens;
        self.reasoning_tokens += usage.reasoning_tokens;
        self.total_tokens += usage.total_tokens;
        self.requests += 1;
        if usage.reported {
            self.reported_requests += 1;
        }
    }

    pub fn cache_hit_rate(&self) -> Option<f64> {
        if self.reported_requests == 0 || self.input_tokens == 0 {
            return None;
        }
        Some(self.cached_tokens as f64 / self.input_tokens as f64)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssistantRecord {
    pub protocol: Protocol,
    pub raw: Value,
    pub text: String,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default)]
    pub usage: Usage,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolResultRecord {
    pub call_id: String,
    pub name: String,
    pub parts: Vec<Part>,
    pub is_error: bool,
    pub duration_ms: u64,
}

impl ToolResultRecord {
    pub fn interrupted(call: &ToolCall, reason: &str) -> Self {
        Self {
            call_id: call.id.clone(),
            name: call.name.clone(),
            parts: vec![Part::text(reason.to_string())],
            is_error: true,
            duration_ms: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ContextItem {
    User(Vec<Part>),
    Assistant(AssistantRecord),
    Tools(Vec<ToolResultRecord>),
}

#[derive(Clone, Debug)]
pub struct RequestContext {
    pub system: String,
    pub items: Vec<ContextItem>,
    pub tools: Vec<ToolDef>,
}

impl RequestContext {
    pub fn tool_count(&self) -> usize {
        self.tools.len()
    }

    pub fn message_count(&self) -> usize {
        self.items.len()
    }
}

#[derive(Clone, Debug)]
pub enum ModelDelta {
    Text(String),
    Reasoning(String),
}

#[derive(Clone, Debug, Default)]
pub struct ToolOutcome {
    pub parts: Vec<Part>,
    pub is_error: bool,
    pub duration_ms: u64,
}

impl ToolOutcome {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            parts: vec![Part::text(text)],
            is_error: false,
            duration_ms: 0,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self {
            parts: vec![Part::text(text)],
            is_error: true,
            duration_ms: 0,
        }
    }

    pub fn cancelled(call: &ToolCall) -> Self {
        Self {
            parts: vec![Part::text(format!(
                "工具调用 `{}` 已取消，未确认完成；可能已经产生了部分副作用。不要假设它完全生效，也不要假设它完全没有发生。",
                call.name
            ))],
            is_error: true,
            duration_ms: 0,
        }
    }
}

pub fn image_part(attachment_id: String, mime: String, name: Option<String>) -> Part {
    Part::Image {
        attachment_id,
        mime,
        name,
    }
}
