use crate::attachment::AttachmentStore;
use crate::config::ModelProfile;
use crate::model::sse::SseEvent;
use crate::model::types::{
    AssistantRecord, ContextItem, ModelDelta, Part, RequestContext, ToolCall,
};
use crate::model::{ProtocolParser, Usage, usage};
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

const RESERVED_PARAMS: &[&str] = &[
    "model",
    "messages",
    "stream",
    "tools",
    "tool_choice",
    "stream_options",
];

pub async fn build_request(
    profile: &ModelProfile,
    ctx: &RequestContext,
    attachments: &AttachmentStore,
    session_id: &str,
) -> Result<Value> {
    for key in profile.params.keys() {
        if RESERVED_PARAMS.contains(&key.as_str()) {
            bail!("模型参数 `{key}` 是 Seed 保留字段，不能通过 params 覆盖");
        }
    }

    let mut messages: Vec<Value> = Vec::new();
    messages.push(json!({
        "role": "system",
        "content": ctx.system,
    }));

    for item in &ctx.items {
        match item {
            ContextItem::User(parts) => {
                messages.push(
                    user_message(parts, attachments, session_id, profile.supports_images).await?,
                );
            }
            ContextItem::Assistant(record) => {
                messages.push(assistant_wire(record));
            }
            ContextItem::Tools(results) => {
                for result in results {
                    let mut texts: Vec<String> = Vec::new();
                    let mut images: Vec<&Part> = Vec::new();
                    for part in &result.parts {
                        match part {
                            Part::Text { text } => texts.push(text.clone()),
                            Part::Image { .. } => images.push(part),
                            Part::File { path, .. } => texts.push(format!("[文件: {path}]")),
                        }
                    }
                    if !images.is_empty() && !profile.supports_images {
                        texts.push(format!(
                            "[{} 张图片输出已省略：当前模型未启用图片输入]",
                            images.len()
                        ));
                    }
                    let content = if texts.is_empty() {
                        "(no output)".to_string()
                    } else {
                        texts.join("\n")
                    };
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": result.call_id,
                        "content": content,
                    }));

                    if !images.is_empty() && profile.supports_images {
                        let mut parts = vec![json!({
                            "type": "text",
                            "text": format!(
                                "以下是工具调用 `{}` 返回的图片，请直接查看图片内容。",
                                result.name
                            )
                        })];
                        for part in images {
                            if let Part::Image {
                                attachment_id,
                                mime,
                                ..
                            } = part
                            {
                                let data = attachments
                                    .load_base64(session_id, attachment_id)
                                    .await
                                    .with_context(|| {
                                        format!("读取工具返回的图片失败: {attachment_id}")
                                    })?;
                                parts.push(json!({
                                    "type": "image_url",
                                    "image_url": { "url": format!("data:{mime};base64,{data}") }
                                }));
                            }
                        }
                        messages.push(json!({ "role": "user", "content": parts }));
                    }
                }
            }
        }
    }

    let mut body = json!({
        "model": profile.model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });

    if !ctx.tools.is_empty() {
        let tools: Vec<Value> = ctx
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    }
                })
            })
            .collect();
        body["tools"] = Value::Array(tools);
        body["tool_choice"] = Value::String("auto".to_string());
    }

    let object = body.as_object_mut().context("内部错误：请求体不是对象")?;
    if let Some(temperature) = profile.temperature {
        object.insert("temperature".to_string(), json!(temperature));
    }
    if let Some(effort) = &profile.reasoning_effort {
        object.insert("reasoning_effort".to_string(), json!(effort));
    }
    if let Some(key) = &profile.cache_key {
        object.insert("prompt_cache_key".to_string(), json!(key));
    }
    if let Some(max) = profile.max_output_tokens
        && !profile.params.contains_key("max_tokens")
        && !profile.params.contains_key("max_completion_tokens")
    {
        if profile.normalized_base_url().contains("api.openai.com") {
            object.insert("max_completion_tokens".to_string(), json!(max));
        } else {
            object.insert("max_tokens".to_string(), json!(max));
        }
    }
    for (key, value) in &profile.params {
        object.insert(key.clone(), value.clone());
    }

    Ok(body)
}

async fn user_message(
    parts: &[Part],
    attachments: &AttachmentStore,
    session_id: &str,
    supports_images: bool,
) -> Result<Value> {
    let mut content: Vec<Value> = Vec::new();
    for part in parts {
        match part {
            Part::Text { text } => content.push(json!({ "type": "text", "text": text })),
            Part::File { path, .. } => content.push(json!({
                "type": "text",
                "text": format!("[用户附加文件: {path}]"),
            })),
            Part::Image {
                attachment_id,
                mime,
                name,
            } => {
                if supports_images {
                    let data = attachments
                        .load_base64(session_id, attachment_id)
                        .await
                        .with_context(|| format!("读取图片附件失败: {attachment_id}"))?;
                    content.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!("data:{mime};base64,{data}")
                        }
                    }));
                } else {
                    content.push(json!({
                        "type": "text",
                        "text": format!(
                            "[图片附件 {} 已省略：当前模型未启用图片输入]",
                            name.as_deref().unwrap_or("image")
                        ),
                    }));
                }
            }
        }
    }
    if content.is_empty() {
        content.push(json!({ "type": "text", "text": "" }));
    }
    let only_text = content.iter().all(|part| part["type"] == "text");
    let content_value = if only_text {
        Value::String(
            content
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        )
    } else {
        Value::Array(content)
    };
    Ok(json!({ "role": "user", "content": content_value }))
}

fn assistant_wire(record: &AssistantRecord) -> Value {
    if record.raw.is_object() && record.raw.get("role").is_some() {
        return record.raw.clone();
    }
    let mut message = json!({
        "role": "assistant",
        "content": if record.text.is_empty() {
            Value::Null
        } else {
            Value::String(record.text.clone())
        },
    });
    if let Some(reasoning) = &record.reasoning
        && !reasoning.is_empty()
    {
        message["reasoning_content"] = Value::String(reasoning.clone());
    }
    if !record.tool_calls.is_empty() {
        let calls: Vec<Value> = record
            .tool_calls
            .iter()
            .map(|call| {
                json!({
                    "id": call.id,
                    "type": "function",
                    "function": {
                        "name": call.name,
                        "arguments": call.raw_arguments.clone().unwrap_or_else(|| call.arguments.to_string()),
                    }
                })
            })
            .collect();
        message["tool_calls"] = Value::Array(calls);
    }
    message
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
pub struct ChatParser {
    text: String,
    reasoning: String,
    calls: BTreeMap<usize, PartialCall>,
    usage: Usage,
    finish_reason: Option<String>,
    done: bool,
}

impl ChatParser {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            reasoning: String::new(),
            calls: BTreeMap::new(),
            usage: Usage::default(),
            finish_reason: None,
            done: false,
        }
    }

    fn append_content(&mut self, value: &Value, deltas: &mut Vec<ModelDelta>) {
        match value {
            Value::String(text) => {
                if !text.is_empty() {
                    self.text.push_str(text);
                    deltas.push(ModelDelta::Text(text.clone()));
                }
            }
            Value::Array(parts) => {
                for part in parts {
                    if part["type"] == "text"
                        && let Some(text) = part["text"].as_str()
                        && !text.is_empty()
                    {
                        self.text.push_str(text);
                        deltas.push(ModelDelta::Text(text.to_string()));
                    }
                }
            }
            _ => {}
        }
    }
}

impl ProtocolParser for ChatParser {
    fn handle(&mut self, event: &SseEvent, deltas: &mut Vec<ModelDelta>) -> Result<()> {
        let data = event.data.trim();
        if data == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let value: Value =
            serde_json::from_str(data).context("解析 Chat Completions SSE JSON 失败")?;
        if let Some(error) = value.get("error") {
            bail!("模型返回错误: {}", error);
        }
        if value.get("usage").is_some_and(Value::is_object) {
            self.usage = usage::openai_chat(&value["usage"]);
        }
        let Some(choices) = value.get("choices").and_then(Value::as_array) else {
            return Ok(());
        };
        for choice in choices {
            let delta = &choice["delta"];
            self.append_content(&delta["content"], deltas);
            if let Some(reasoning) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str)
                && !reasoning.is_empty()
            {
                self.reasoning.push_str(reasoning);
                deltas.push(ModelDelta::Reasoning(reasoning.to_string()));
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for tool_call in tool_calls {
                    let index =
                        tool_call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let entry = self.calls.entry(index).or_default();
                    if let Some(id) = tool_call.get("id").and_then(Value::as_str)
                        && !id.is_empty()
                    {
                        entry.id = id.to_string();
                    }
                    if let Some(name) = tool_call
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str)
                    {
                        entry.name.push_str(name);
                    }
                    if let Some(arguments) = tool_call
                        .get("function")
                        .and_then(|f| f.get("arguments"))
                        .and_then(Value::as_str)
                    {
                        entry.arguments.push_str(arguments);
                    }
                }
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                self.finish_reason = Some(reason.to_string());
            }
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<AssistantRecord> {
        let mut tool_calls = Vec::new();
        for (index, partial) in self.calls {
            let id = if partial.id.is_empty() {
                format!("call_{}", Uuid::new_v4())
            } else {
                partial.id
            };
            let name = partial.name;
            if name.is_empty() {
                bail!("模型返回了没有函数名的工具调用（index {index}）");
            }
            let raw_arguments = partial.arguments;
            let arguments = if raw_arguments.trim().is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&raw_arguments).unwrap_or(Value::Null)
            };
            tool_calls.push(ToolCall {
                id,
                name,
                arguments,
                raw_arguments: Some(raw_arguments),
            });
        }

        if tool_calls.is_empty()
            && self.text.is_empty()
            && self.reasoning.is_empty()
            && self.finish_reason.is_none()
        {
            bail!("模型流结束，但没有返回文本、工具调用或结束原因");
        }

        let mut raw = json!({
            "role": "assistant",
            "content": if self.text.is_empty() {
                Value::Null
            } else {
                Value::String(self.text.clone())
            },
        });
        if !self.reasoning.is_empty() {
            raw["reasoning_content"] = Value::String(self.reasoning.clone());
        }
        if !tool_calls.is_empty() {
            let calls: Vec<Value> = tool_calls
                .iter()
                .map(|call| {
                    json!({
                        "id": call.id,
                        "type": "function",
                        "function": {
                            "name": call.name,
                            "arguments": call.raw_arguments.clone().unwrap_or_default(),
                        }
                    })
                })
                .collect();
            raw["tool_calls"] = Value::Array(calls);
        }

        Ok(AssistantRecord {
            protocol: crate::config::Protocol::OpenAiChat,
            raw,
            text: self.text,
            reasoning: if self.reasoning.is_empty() {
                None
            } else {
                Some(self.reasoning)
            },
            tool_calls,
            usage: self.usage,
            finish_reason: self.finish_reason,
        })
    }
}

pub fn reserved_params() -> &'static [&'static str] {
    RESERVED_PARAMS
}

#[allow(dead_code)]
fn _assert_map(_: Map<String, Value>) {}
