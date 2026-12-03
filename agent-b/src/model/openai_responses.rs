use crate::attachment::AttachmentStore;
use crate::config::ModelProfile;
use crate::model::sse::SseEvent;
use crate::model::types::{
    AssistantRecord, ContextItem, ModelDelta, Part, RequestContext, ToolCall,
};
use crate::model::{ProtocolParser, Usage, usage};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

const RESERVED_PARAMS: &[&str] = &[
    "model",
    "input",
    "instructions",
    "stream",
    "tools",
    "tool_choice",
    "include",
    "store",
    "reasoning",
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

    let mut input: Vec<Value> = Vec::new();
    for item in &ctx.items {
        match item {
            ContextItem::User(parts) => {
                input.push(
                    input_message(parts, attachments, session_id, profile.supports_images).await?,
                );
            }
            ContextItem::Assistant(record) => {
                if let Some(items) = record.raw.as_array() {
                    for value in items {
                        if value.get("type").and_then(Value::as_str) == Some("reasoning") {
                            let encrypted = value
                                .get("encrypted_content")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            if encrypted.is_empty() {
                                // Stateless requests cannot replay reasoning items without
                                // encrypted content. It stays in local history and in the UI.
                                continue;
                            }
                        }
                        input.push(value.clone());
                    }
                } else if !record.text.is_empty() {
                    input.push(json!({
                        "role": "assistant",
                        "content": [{ "type": "input_text", "text": record.text }]
                    }));
                }
            }
            ContextItem::Tools(results) => {
                for result in results {
                    let mut texts = Vec::new();
                    let mut images = Vec::new();
                    for part in &result.parts {
                        match part {
                            Part::Text { text } => texts.push(text.clone()),
                            Part::Image { mime, .. } => images.push((part, mime.clone())),
                            Part::File { path, .. } => texts.push(format!("[文件: {path}]")),
                        }
                    }
                    if !images.is_empty() && !profile.supports_images {
                        texts.push(format!(
                            "[{} 张图片输出已省略：当前模型未启用图片输入]",
                            images.len()
                        ));
                    }
                    let output = if images.is_empty() || !profile.supports_images {
                        Value::String(if texts.is_empty() {
                            "(no output)".to_string()
                        } else {
                            texts.join("\n")
                        })
                    } else {
                        let mut content: Vec<Value> = Vec::new();
                        let joined = if texts.is_empty() {
                            "(no text output)".to_string()
                        } else {
                            texts.join("\n")
                        };
                        content.push(json!({ "type": "input_text", "text": joined }));
                        for (part, _) in images {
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
                                content.push(json!({
                                    "type": "input_image",
                                    "image_url": format!("data:{mime};base64,{data}"),
                                }));
                            }
                        }
                        Value::Array(content)
                    };
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": result.call_id,
                        "output": output,
                    }));
                }
            }
        }
    }

    let mut body = json!({
        "model": profile.model,
        "instructions": ctx.system,
        "input": input,
        "stream": true,
        "store": false,
    });

    if !ctx.tools.is_empty() {
        let tools: Vec<Value> = ctx
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                    "strict": false,
                })
            })
            .collect();
        body["tools"] = Value::Array(tools);
        body["tool_choice"] = Value::String("auto".to_string());
    }

    let object = body.as_object_mut().context("内部错误：请求体不是对象")?;
    if profile.include_encrypted_reasoning {
        object.insert(
            "include".to_string(),
            json!(["reasoning.encrypted_content"]),
        );
    }
    if let Some(max) = profile.max_output_tokens {
        object.insert("max_output_tokens".to_string(), json!(max));
    }
    if let Some(temperature) = profile.temperature {
        object.insert("temperature".to_string(), json!(temperature));
    }
    if let Some(effort) = &profile.reasoning_effort {
        object.insert(
            "reasoning".to_string(),
            json!({ "effort": effort, "summary": "auto" }),
        );
    }
    if let Some(key) = &profile.cache_key {
        object.insert("prompt_cache_key".to_string(), json!(key));
    }
    for (key, value) in &profile.params {
        object.insert(key.clone(), value.clone());
    }

    Ok(body)
}

async fn input_message(
    parts: &[Part],
    attachments: &AttachmentStore,
    session_id: &str,
    supports_images: bool,
) -> Result<Value> {
    let mut content: Vec<Value> = Vec::new();
    for part in parts {
        match part {
            Part::Text { text } => content.push(json!({ "type": "input_text", "text": text })),
            Part::File { path, .. } => content.push(json!({
                "type": "input_text",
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
                        "type": "input_image",
                        "image_url": format!("data:{mime};base64,{data}"),
                    }));
                } else {
                    content.push(json!({
                        "type": "input_text",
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
        content.push(json!({ "type": "input_text", "text": "" }));
    }
    Ok(json!({ "role": "user", "content": content }))
}

#[derive(Default)]
pub struct ResponsesParser {
    items: BTreeMap<usize, Value>,
    text: String,
    reasoning: String,
    usage: Usage,
    response: Option<Value>,
}

impl ResponsesParser {
    pub fn new() -> Self {
        Self::default()
    }

    fn output_index(value: &Value) -> usize {
        value
            .get("output_index")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize
    }

    fn append_arguments(&mut self, index: usize, delta: &str) {
        if let Some(item) = self.items.get_mut(&index) {
            let current = item
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            item["arguments"] = Value::String(format!("{current}{delta}"));
        }
    }
}

impl ProtocolParser for ResponsesParser {
    fn handle(&mut self, event: &SseEvent, deltas: &mut Vec<ModelDelta>) -> Result<()> {
        let value: Value =
            serde_json::from_str(&event.data).context("解析 Responses SSE JSON 失败")?;
        if let Some(error) = value.get("error")
            && !error.is_null()
        {
            bail!("模型返回错误: {error}");
        }
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .or(event.event.as_deref())
            .unwrap_or("");
        match kind {
            "response.output_item.added" | "response.output_item.done" => {
                let index = Self::output_index(&value);
                if let Some(item) = value.get("item") {
                    self.items.insert(index, item.clone());
                }
            }
            "response.output_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    self.text.push_str(delta);
                    deltas.push(ModelDelta::Text(delta.to_string()));
                }
            }
            "response.refusal.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    self.text.push_str(delta);
                    deltas.push(ModelDelta::Text(delta.to_string()));
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    self.reasoning.push_str(delta);
                    deltas.push(ModelDelta::Reasoning(delta.to_string()));
                }
            }
            "response.function_call_arguments.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str) {
                    let index = Self::output_index(&value);
                    self.append_arguments(index, delta);
                }
            }
            "response.function_call_arguments.done" => {
                if let Some(arguments) = value.get("arguments").and_then(Value::as_str) {
                    let index = Self::output_index(&value);
                    if let Some(item) = self.items.get_mut(&index) {
                        item["arguments"] = Value::String(arguments.to_string());
                    }
                }
            }
            "response.completed" | "response.incomplete" => {
                if let Some(response) = value.get("response") {
                    self.usage = usage::openai_responses(&response["usage"]);
                    self.response = Some(response.clone());
                }
            }
            "response.failed" => {
                let message = value
                    .pointer("/response/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("模型响应失败");
                bail!("模型返回错误: {message}");
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<AssistantRecord> {
        let response = self
            .response
            .context("Responses 流结束，但没有收到 response.completed")?;
        let output = response
            .get("output")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| self.items.values().cloned().collect());

        let text = if self.text.is_empty() {
            extract_message_text(&output)
        } else {
            self.text.clone()
        };

        let mut tool_calls = Vec::new();
        for item in &output {
            if item.get("type").and_then(Value::as_str) != Some("function_call") {
                continue;
            }
            let id = item
                .get("call_id")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{}", Uuid::new_v4()));
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                bail!("模型返回了没有函数名的 function_call");
            }
            let raw_arguments = item
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}")
                .to_string();
            let arguments = serde_json::from_str(&raw_arguments).unwrap_or(Value::Null);
            tool_calls.push(ToolCall {
                id,
                name,
                arguments,
                raw_arguments: Some(raw_arguments),
            });
        }

        if text.is_empty() && self.reasoning.is_empty() && tool_calls.is_empty() {
            bail!("Responses 流结束，但没有文本或工具调用");
        }

        let finish_reason = response
            .get("incomplete_details")
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str)
            .or_else(|| response.get("status").and_then(Value::as_str))
            .map(str::to_string);

        Ok(AssistantRecord {
            protocol: crate::config::Protocol::OpenAiResponses,
            raw: Value::Array(output),
            text,
            reasoning: if self.reasoning.is_empty() {
                None
            } else {
                Some(self.reasoning)
            },
            tool_calls,
            usage: self.usage,
            finish_reason,
        })
    }
}

fn extract_message_text(output: &[Value]) -> String {
    let mut text = String::new();
    for item in output {
        if item.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        if let Some(content) = item.get("content").and_then(Value::as_array) {
            for part in content {
                if part.get("type").and_then(Value::as_str) == Some("output_text")
                    && let Some(chunk) = part.get("text").and_then(Value::as_str)
                {
                    text.push_str(chunk);
                }
            }
        }
    }
    text
}
