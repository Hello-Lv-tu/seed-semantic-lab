use crate::config::{ModelProfile, Protocol};
use crate::model::{
    AssistantRecord, ContextItem, Part, RequestContext, ToolResultRecord, Usage, UsageTotals,
    parts_text,
};
use crate::session::{SessionRecord, SessionStore, StoredEvent};
use crate::tools;
use crate::util;
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const KIND_USER_MESSAGE: &str = "user_message";
pub const KIND_ASSISTANT_MESSAGE: &str = "assistant_message";
pub const KIND_TOOL_RESULT: &str = "tool_result";
pub const KIND_TURN_FINISHED: &str = "turn_finished";
pub const KIND_ERROR: &str = "error";
pub const KIND_NOTE: &str = "note";

pub fn build_system_prompt(cwd: &Path, duplex: bool) -> String {
    if duplex {
        return build_duplex_system_prompt(cwd);
    }
    let rules = load_project_rules(cwd);
    let rules_text = match &rules {
        Some((path, content)) => format!(
            "Project rules from {}:\n{}",
            util::display_path(cwd, path),
            content
        ),
        None => {
            "Project rules: no AGENTS.md found in the working directory or its parents.".to_string()
        }
    };
    let cwd_display = util::absolute_path(cwd, Path::new("."))
        .to_string_lossy()
        .to_string();

    format!(
        r#"You are Seed, a lightweight local-first coding agent running on {os} ({arch}).
Working directory: {cwd}
You have the user's filesystem and shell permissions. There is no application-level sandbox.

{rules}

Operating principles:
- Inspect the repository before editing. Use Read before Edit, and prefer Grep/Glob over guessing paths.
- Keep changes focused on the user's request. Do not refactor unrelated code.
- Tool calls in one assistant response may run concurrently. Read, Grep and Glob run in parallel; Write, Edit and Shell are serial barriers.
- When several tool calls are independent, you may issue them together. Do not assume they execute in the order listed.
- Never invent file contents, command output or tool results. If a tool fails, report the failure and adapt.
- Preserve existing encodings, BOMs and line endings. Windows paths, Chinese filenames, CRLF and UTF-8/UTF-16/GB18030 matter.
- Prefer small, verifiable steps. Run relevant tests or builds when practical.
- The user may queue messages, steer mid-turn, or stop the task. Treat their latest instruction as authoritative.
- Context: the conversation is append-only. Do not ask to rewrite earlier turns.

## Proposition-driven exploration protocol (V0.3 experiment)
- The user gives the original proposition. Your job is not to prove it. Propose candidate sub-propositions by changing conditions: object/state/environment, module boundary, ordering, failure mode, or a dependency. These are examples of moves, not a checklist.
- Do not register the original proposition itself, or a paraphrase of it, as a candidate proposition. The first proposition must change at least one condition and have a verification plan.
- Use Graph propose with explicit `conditions`, a `verification_plan`, `source`, and `depends_on`. A proposition without a plan is a note, not an experiment.
- Verify with Read/Grep/Shell/tests, then Graph verify with verdict supported/refuted and evidence_kind source/log/test plus a concrete `source` (path:line or tool:<call id>). Reasoning alone cannot support or refute; use unknown.
- Unknown is a valid result. Graph verify unknown requires a `risk`: what evidence is missing, what it could affect, and the next check.
- The program selects the next focus from your propositions. Duplicate propositions/conditions, invalid evidence, and reusing invalidated premises lower priority; genuine new evidence raises it. The injected focus is generated from your graph, not the user.
- If a premise is refuted, its dependants become invalid. Do not reuse them.
- Existing background knowledge may be used directly; do not re-derive common facts. Distinguish: existing knowledge, observed Seed behavior, unverified hypothesis, verified experiment conclusion.
- Before the final JSON, every finding must have a graph_id pointing to a Graph node whose status is supported or refuted. If it is only a hypothesis, put it under unknowns instead.
- Final answers must separate verified facts, semantic hypotheses and unknown risks.
"#,
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        cwd = cwd_display,
        rules = rules_text,
    )
}

fn build_duplex_system_prompt(cwd: &Path) -> String {
    let cwd_display = util::absolute_path(cwd, Path::new("."))
        .to_string_lossy()
        .to_string();
    format!(
        r#"You are Seed Duplex, a read-only consulting assistant running beside another Seed coding agent.
Working directory: {cwd}
The main agent runs independently. You have your own conversation and model configuration.

Use the InspectAgent tool when you need the main agent's current status, recent tool calls, tool results or progress. It returns a recent snapshot, not the full history. Do not ask for or assume the main agent's entire transcript.

Your defaults:
- Explain what the main agent is doing, why it might be doing it, and whether the approach looks reasonable.
- You may read files with Read/Grep/Glob to ground your analysis, but do not modify files or run commands that change state.
- Do not claim to have changed the main agent's files or task.
- Do not inject your discussion into the main agent's context. If the user wants to send a conclusion to the main agent, they will use the client's steering action.
- Keep answers concise and specific. Cite paths and observed events when useful.
"#,
        cwd = cwd_display,
    )
}

pub fn load_project_rules(cwd: &Path) -> Option<(PathBuf, String)> {
    let mut current = Some(util::absolute_path(cwd, Path::new(".")));
    for _ in 0..8 {
        let dir = current?;
        let candidate = dir.join("AGENTS.md");
        if candidate.is_file() {
            let text = std::fs::read_to_string(&candidate).ok()?;
            let (text, truncated) = util::truncate_bytes(&text, 32 * 1024);
            let content = if truncated {
                format!("{text}\n… [项目规则已截断]")
            } else {
                text
            };
            return Some((candidate, content));
        }
        current = dir.parent().map(Path::to_path_buf);
    }
    None
}

pub fn build_transcript(events: &[StoredEvent]) -> Result<Vec<ContextItem>> {
    let mut items: Vec<ContextItem> = Vec::new();
    let mut pending: Option<AssistantRecord> = None;
    let mut results: BTreeMap<String, ToolResultRecord> = BTreeMap::new();

    for event in events {
        match event.kind.as_str() {
            KIND_USER_MESSAGE => {
                flush_pending(&mut items, &mut pending, &mut results);
                let parts: Vec<Part> =
                    serde_json::from_value(event.payload.get("parts").cloned().unwrap_or_default())
                        .unwrap_or_default();
                items.push(ContextItem::User(parts));
            }
            KIND_ASSISTANT_MESSAGE => {
                flush_pending(&mut items, &mut pending, &mut results);
                let record: AssistantRecord = serde_json::from_value(event.payload.clone())
                    .with_context(|| format!("会话事件 #{} 的助手消息无法解析", event.seq))?;
                pending = Some(record);
            }
            KIND_TOOL_RESULT => {
                let record: ToolResultRecord = serde_json::from_value(event.payload.clone())
                    .with_context(|| format!("会话事件 #{} 的工具结果无法解析", event.seq))?;
                if pending.as_ref().is_some_and(|assistant| {
                    assistant
                        .tool_calls
                        .iter()
                        .any(|call| call.id == record.call_id)
                }) {
                    results.entry(record.call_id.clone()).or_insert(record);
                }
            }
            _ => {}
        }
    }
    flush_pending(&mut items, &mut pending, &mut results);
    Ok(items)
}

fn flush_pending(
    items: &mut Vec<ContextItem>,
    pending: &mut Option<AssistantRecord>,
    results: &mut BTreeMap<String, ToolResultRecord>,
) {
    let Some(assistant) = pending.take() else {
        results.clear();
        return;
    };
    items.push(ContextItem::Assistant(assistant.clone()));
    if assistant.tool_calls.is_empty() {
        results.clear();
        return;
    }
    let mut tool_results = Vec::with_capacity(assistant.tool_calls.len());
    for call in &assistant.tool_calls {
        if let Some(result) = results.remove(&call.id) {
            tool_results.push(result);
        } else {
            tool_results.push(ToolResultRecord::interrupted(
                call,
                "工具调用没有记录到结果（可能在完成前中断），Seed 没有自动重试它。不要假设该操作已经成功。",
            ));
        }
    }
    results.clear();
    items.push(ContextItem::Tools(tool_results));
}

pub fn build_request_context(
    profile: &ModelProfile,
    duplex: bool,
    system_prompt: &str,
    events: &[StoredEvent],
) -> Result<RequestContext> {
    let items = build_transcript(events)?;
    for item in &items {
        if let ContextItem::Assistant(record) = item
            && record.protocol != profile.protocol
        {
            bail!(
                "会话历史使用协议 `{}`，当前模型 `{}` 使用 `{}`。请在原会话继续使用相同协议，或新建会话",
                record.protocol.label(),
                profile.name,
                profile.protocol.label()
            );
        }
    }
    Ok(RequestContext {
        system: system_prompt.to_string(),
        items,
        tools: tools::definitions(duplex),
    })
}

#[derive(Clone, Debug, Default)]
pub struct ContextEstimate {
    pub system_tokens: u64,
    pub tools_tokens: u64,
    pub messages_tokens: u64,
    pub total_tokens: u64,
    pub image_count: usize,
    pub message_count: usize,
    pub tool_definition_count: usize,
    pub per_item: Vec<(String, u64)>,
}

pub fn estimate_context(ctx: &RequestContext) -> ContextEstimate {
    let system_tokens = util::estimate_tokens(&ctx.system) + 4;
    let tools_tokens = ctx
        .tools
        .iter()
        .map(|tool| {
            let json = serde_json::to_string(tool).unwrap_or_default();
            util::estimate_tokens(&json) + 8
        })
        .sum::<u64>();
    let mut messages_tokens = 0u64;
    let mut image_count = 0usize;
    let mut per_item = Vec::new();
    for (index, item) in ctx.items.iter().enumerate() {
        let (label, tokens) = match item {
            ContextItem::User(parts) => {
                let mut tokens = 4;
                for part in parts {
                    match part {
                        Part::Text { text } => tokens += util::estimate_tokens(text),
                        Part::Image { .. } => {
                            image_count += 1;
                            tokens += 1_000;
                        }
                        Part::File { path, .. } => {
                            tokens += util::estimate_tokens(path) + 8;
                        }
                    }
                }
                (format!("#{index} user"), tokens)
            }
            ContextItem::Assistant(record) => {
                let raw = serde_json::to_string(&record.raw).unwrap_or_default();
                let tokens = util::estimate_tokens(&raw) + 8;
                (format!("#{index} assistant"), tokens)
            }
            ContextItem::Tools(results) => {
                let mut tokens = 0;
                for result in results {
                    tokens += 4;
                    for part in &result.parts {
                        match part {
                            Part::Text { text } => tokens += util::estimate_tokens(text),
                            Part::Image { .. } => {
                                image_count += 1;
                                tokens += 1_000;
                            }
                            Part::File { path, .. } => tokens += util::estimate_tokens(path),
                        }
                    }
                }
                (format!("#{index} tools({})", results.len()), tokens)
            }
        };
        messages_tokens += tokens;
        per_item.push((label, tokens));
    }
    ContextEstimate {
        system_tokens,
        tools_tokens,
        messages_tokens,
        total_tokens: system_tokens + tools_tokens + messages_tokens,
        image_count,
        message_count: ctx.items.len(),
        tool_definition_count: ctx.tools.len(),
        per_item,
    }
}

pub fn last_assistant_usage(events: &[StoredEvent]) -> Option<Usage> {
    events.iter().rev().find_map(|event| {
        if event.kind != KIND_ASSISTANT_MESSAGE {
            return None;
        }
        let record: AssistantRecord = serde_json::from_value(event.payload.clone()).ok()?;
        if record.usage.reported {
            Some(record.usage)
        } else {
            None
        }
    })
}

pub async fn inspection_report(
    store: &SessionStore,
    profile: &ModelProfile,
    session: &SessionRecord,
) -> Result<String> {
    let events = store.load_events(&session.id).await?;
    let duplex = session.kind == "duplex";
    let ctx = build_request_context(profile, duplex, &session.system_prompt, &events)?;
    let estimate = estimate_context(&ctx);
    let window = profile.context_window.max(1);
    let percent = estimate.total_tokens as f64 / window as f64 * 100.0;

    let mut out = String::new();
    out.push_str(&format!(
        "会话: {} ({})\n模型: {} / {} ({})\n工作目录: {}\n创建: {}  更新: {}\n状态: {}\n\n",
        session.title,
        session.id,
        profile.name,
        profile.model,
        profile.protocol.label(),
        session.cwd,
        util::format_time(session.created_at),
        util::format_time(session.updated_at),
        session.status
    ));

    out.push_str("== 系统提示词 ==\n");
    out.push_str(&session.system_prompt);
    out.push_str("\n\n== 工具定义 ==\n");
    for tool in &ctx.tools {
        out.push_str(&format!(
            "- {} ({} 字节)\n",
            tool.name,
            serde_json::to_string(tool).map(|s| s.len()).unwrap_or(0)
        ));
    }
    out.push_str("\n== 有效上下文 ==\n");
    for (label, tokens) in &estimate.per_item {
        let index = label
            .trim_start_matches('#')
            .split_whitespace()
            .next()
            .and_then(|n| n.parse::<usize>().ok());
        let preview = index
            .and_then(|i| ctx.items.get(i))
            .map(item_preview)
            .unwrap_or_default();
        out.push_str(&format!("{label}: ~{tokens} tokens  {preview}\n"));
    }

    out.push_str("\n== Token 统计 ==\n");
    let percent_text = format!("{percent:.1}");
    out.push_str(&format!(
        "估算（只用于本地观测，不是服务端实报）: system ~{}, tools ~{}, messages ~{}, total ~{} ({}% of {})\n",
        estimate.system_tokens,
        estimate.tools_tokens,
        estimate.messages_tokens,
        estimate.total_tokens,
        percent_text,
        window
    ));
    out.push_str(&format!(
        "消息数: {}，工具定义: {}，图片: {}\n",
        estimate.message_count, estimate.tool_definition_count, estimate.image_count
    ));
    if let Some(last) = last_assistant_usage(&events) {
        out.push_str(&format!(
            "最近一次服务端用量: input {}, output {}, cached {}, cache_write {}, reasoning {}\n",
            last.input_tokens,
            last.output_tokens,
            last.cached_tokens,
            last.cache_write_tokens,
            last.reasoning_tokens
        ));
        out.push_str(&format!(
            "最近缓存命中率（服务端上报）: {}\n",
            last.cache_hit_rate()
                .map(|rate| format!("{:.2}%", rate * 100.0))
                .unwrap_or_else(|| "不可用".to_string())
        ));
    } else {
        out.push_str("最近一次服务端用量: 无（尚未完成模型请求或服务端未上报）\n");
    }
    out.push_str(&format_usage_totals(&session.usage));

    Ok(out)
}

fn format_usage_totals(totals: &UsageTotals) -> String {
    format!(
        "累计: requests {}, input {}, output {}, cached {}, cache_write {}, reasoning {}, total {}\n累计缓存命中率（服务端上报）: {}\n",
        totals.requests,
        totals.input_tokens,
        totals.output_tokens,
        totals.cached_tokens,
        totals.cache_write_tokens,
        totals.reasoning_tokens,
        totals.total_tokens,
        totals
            .cache_hit_rate()
            .map(|rate| format!("{:.2}%", rate * 100.0))
            .unwrap_or_else(|| "不可用".to_string())
    )
}

fn item_preview(item: &ContextItem) -> String {
    match item {
        ContextItem::User(parts) => format!("user: {}", util::one_line(&parts_text(parts), 120)),
        ContextItem::Assistant(record) => {
            let tools = record
                .tool_calls
                .iter()
                .map(|call| call.name.as_str())
                .collect::<Vec<_>>()
                .join(",");
            format!(
                "assistant: {} [tools: {}]",
                util::one_line(&record.text, 120),
                tools
            )
        }
        ContextItem::Tools(results) => {
            let summary = results
                .iter()
                .map(|result| {
                    format!(
                        "{}:{}",
                        result.name,
                        if result.is_error { "err" } else { "ok" }
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("tools: {summary}")
        }
    }
}

pub fn protocol_label(protocol: Protocol) -> &'static str {
    protocol.label()
}
