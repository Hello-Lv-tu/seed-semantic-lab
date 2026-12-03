pub mod edit;
pub mod glob;
pub mod graph;
pub mod grep;
pub mod inspect;
pub mod read;
pub mod scheduler;
#[cfg(test)]
mod scheduler_tests;
pub mod shell;
pub mod write;

use crate::attachment::AttachmentStore;
use crate::model::{Part, ToolCall, ToolDef, ToolOutcome};
use crate::session::SessionStore;
use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct ToolContext {
    pub cwd: PathBuf,
    pub session_id: String,
    pub attachments: Arc<AttachmentStore>,
    pub store: Arc<SessionStore>,
    pub observer_session: Option<String>,
    pub supports_images: bool,
    pub shell_timeout: Duration,
    pub max_read_lines: usize,
    pub output_bytes: usize,
    pub cancel: CancellationToken,
    pub semantic: Option<std::sync::Arc<std::sync::Mutex<crate::semantic::SemanticGraph>>>,
}

pub fn definitions(duplex: bool) -> Vec<ToolDef> {
    if duplex {
        // The duplex assistant is read-only by design: it can ground its analysis
        // with Read/Grep/Glob and inspect the main agent, but cannot modify files
        // or run state-changing commands.
        return vec![
            read::definition(),
            grep::definition(),
            glob::definition(),
            inspect::definition(),
        ];
    }
    vec![
        read::definition(),
        write::definition(),
        edit::definition(),
        grep::definition(),
        glob::definition(),
        shell::definition(),
    ]
}

pub async fn execute(call: ToolCall, ctx: ToolContext) -> ToolOutcome {
    let started = Instant::now();
    if ctx.cancel.is_cancelled() {
        let mut outcome = ToolOutcome::cancelled(&call);
        outcome.duration_ms = started.elapsed().as_millis() as u64;
        return outcome;
    }

    let result: Result<Vec<Part>> = match call.name.as_str() {
        "Read" => read::run(&call, &ctx).await,
        "Write" => write::run(&call, &ctx).await,
        "Edit" => edit::run(&call, &ctx).await,
        "Grep" => grep::run(&call, &ctx).await,
        "Glob" => glob::run(&call, &ctx).await,
        "Shell" => shell::run(&call, &ctx).await,
        "InspectAgent" => inspect::run(&call, &ctx).await,
        "Graph" => graph::run(&call, &ctx).await,
        other => Err(anyhow::anyhow!(
            "未知工具 `{other}`。可用工具: Read, Write, Edit, Grep, Glob, Shell{}",
            if ctx.observer_session.is_some() {
                ", InspectAgent"
            } else {
                ""
            }
        )),
    };

    let mut outcome = match result {
        Ok(parts) => ToolOutcome {
            parts,
            is_error: false,
            duration_ms: 0,
        },
        Err(error) => ToolOutcome::error(format!("Error: {error:#}")),
    };
    outcome.duration_ms = started.elapsed().as_millis() as u64;
    outcome
}

pub fn parse_args<T: DeserializeOwned>(call: &ToolCall) -> Result<T> {
    let value = if !call.arguments.is_null() {
        call.arguments.clone()
    } else if let Some(raw) = &call.raw_arguments {
        if raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(raw)
                .with_context(|| format!("工具 `{}` 的参数不是有效 JSON", call.name))?
        }
    } else {
        json!({})
    };
    serde_json::from_value(value).with_context(|| {
        format!(
            "工具 `{}` 的参数不符合 schema，收到: {}",
            call.name,
            call.arguments_description()
        )
    })
}

pub fn is_read_only(name: &str) -> bool {
    matches!(name, "Read" | "Grep" | "Glob" | "InspectAgent")
}

pub fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

pub fn text_output(text: impl Into<String>) -> Vec<Part> {
    vec![Part::text(text)]
}
