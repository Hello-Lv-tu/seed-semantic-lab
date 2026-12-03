use super::{ToolContext, parse_args, schema};
use crate::model::{Part, ToolCall, ToolDef, parts_text};
use crate::util;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Args {
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    include_tool_output: Option<bool>,
}

pub fn definition() -> ToolDef {
    ToolDef {
        name: "InspectAgent".to_string(),
        description: "Read a snapshot of another agent's recent status and events. Read-only. Use it only when you need to know what the other agent is doing; do not assume it contains the full history.".to_string(),
        parameters: schema(
            json!({
                "limit": {
                    "type": "integer",
                    "description": "Number of recent events to include. Default 30, max 100."
                },
                "include_tool_output": {
                    "type": "boolean",
                    "description": "Include short tool result previews. Default true."
                }
            }),
            &[],
        ),
    }
}

pub async fn run(call: &ToolCall, ctx: &ToolContext) -> Result<Vec<Part>> {
    let args: Args = parse_args(call)?;
    let Some(target) = &ctx.observer_session else {
        bail!("InspectAgent 只在全双工助手中可用");
    };
    let session = ctx
        .store
        .get_session(target)
        .await?
        .with_context(|| format!("观察目标会话不存在: {target}"))?;
    let limit = args.limit.unwrap_or(30).clamp(1, 100);
    let include_tool_output = args.include_tool_output.unwrap_or(true);
    let events = ctx.store.recent_events(target, limit).await?;

    let mut out = String::new();
    out.push_str(&format!(
        "目标会话: {} ({})\n运行状态: {}\n工作目录: {}\n最近 {} 个持久化事件（旧→新）:\n",
        session.title,
        session.id,
        session.status,
        session.cwd,
        events.len()
    ));
    for event in &events {
        let summary = summarize(event, include_tool_output);
        if summary.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "[#{} {}] {}\n",
            event.seq,
            util::format_time(event.at),
            summary
        ));
        if out.len() >= ctx.output_bytes {
            out.push_str("… [快照已达到输出上限]\n");
            break;
        }
    }
    out.push_str(
        "\n说明：这是按需读取的最近事件快照，不是完整历史。未显示的事件仍然可能存在；不要假设未显示即未发生。",
    );
    let (out, _) = util::truncate_bytes(&out, ctx.output_bytes);
    Ok(vec![Part::text(out)])
}

fn summarize(event: &crate::session::StoredEvent, include_tool_output: bool) -> String {
    let payload = &event.payload;
    match event.kind.as_str() {
        "user_message" => {
            let parts: Vec<Part> =
                serde_json::from_value(payload.get("parts").cloned().unwrap_or_default())
                    .unwrap_or_default();
            let text = parts_text(&parts);
            format!("用户: {}", util::one_line(&text, 500))
        }
        "assistant_message" => {
            let text = payload
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let mut tools = Vec::new();
            if let Some(calls) = payload.get("tool_calls").and_then(|v| v.as_array()) {
                for call in calls {
                    if let Some(name) = call.get("name").and_then(|v| v.as_str()) {
                        tools.push(name.to_string());
                    }
                }
            }
            let mut line = format!("助手: {}", util::one_line(text, 500));
            if !tools.is_empty() {
                line.push_str(&format!(" [工具调用: {}]", tools.join(", ")));
            }
            line
        }
        "tool_result" => {
            let name = payload
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("tool");
            let is_error = payload
                .get("is_error")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !include_tool_output {
                return format!(
                    "工具结果 {name}{}",
                    if is_error {
                        "（失败）"
                    } else {
                        "（成功）"
                    }
                );
            }
            let parts: Vec<Part> =
                serde_json::from_value(payload.get("parts").cloned().unwrap_or_default())
                    .unwrap_or_default();
            let text = parts_text(&parts);
            format!(
                "工具结果 {name}{}: {}",
                if is_error {
                    "（失败）"
                } else {
                    "（成功）"
                },
                util::one_line(&text, 500)
            )
        }
        "turn_finished" => {
            let reason = payload
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            format!("回合结束: {reason}")
        }
        "error" => format!(
            "错误: {}",
            payload
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
        ),
        "note" => format!(
            "备注: {}",
            payload.get("text").and_then(|v| v.as_str()).unwrap_or("")
        ),
        _ => String::new(),
    }
}
