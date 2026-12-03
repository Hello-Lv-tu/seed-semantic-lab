use super::{ToolContext, parse_args, schema};
use crate::model::{Part, ToolCall, ToolDef};
use crate::util;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Args {
    path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

pub fn definition() -> ToolDef {
    ToolDef {
        name: "Edit".to_string(),
        description: "Replace an exact string in a text file. Fails when old_string is not found or matches more than once, unless replace_all is explicitly true. Preserves encoding, BOM and line endings.".to_string(),
        parameters: schema(
            json!({
                "path": {
                    "type": "string",
                    "description": "File path, relative to the working directory or absolute."
                },
                "old_string": {
                    "type": "string",
                    "description": "Exact text to replace. Must be unique unless replace_all is true."
                },
                "new_string": {
                    "type": "string",
                    "description": "Replacement text."
                },
                "replace_all": {
                    "type": "boolean",
                    "description": "Replace every occurrence. Default false."
                }
            }),
            &["path", "old_string", "new_string"],
        ),
    }
}

pub async fn run(call: &ToolCall, ctx: &ToolContext) -> Result<Vec<Part>> {
    let args: Args = parse_args(call)?;
    if args.path.trim().is_empty() {
        bail!("path 不能为空");
    }
    if args.old_string.is_empty() {
        bail!("old_string 不能为空");
    }
    if args.old_string == args.new_string {
        bail!("old_string 与 new_string 相同，没有修改");
    }
    let path = util::resolve_path(&ctx.cwd, &args.path);
    let display = util::display_path(&ctx.cwd, &path);
    if !path.exists() {
        bail!("文件不存在: {display}");
    }
    if path.is_dir() {
        bail!("目标是目录，不能编辑: {display}");
    }

    let path_for_read = path.clone();
    let decoded = tokio::task::spawn_blocking(move || util::read_text_file(&path_for_read))
        .await
        .context("读取文件任务失败")??;

    let original = decoded.text.replace("\r\n", "\n");
    let old = args.old_string.replace("\r\n", "\n");
    let new = args.new_string.replace("\r\n", "\n");
    let occurrences = original.matches(&old).count();
    if occurrences == 0 {
        bail!("在 {display} 中找不到 old_string");
    }
    if occurrences > 1 && !args.replace_all {
        let lines = match_lines(&original, &old, 3);
        bail!(
            "old_string 在 {display} 中匹配到 {occurrences} 处（行 {}）。请提供更精确的上下文，或显式设置 replace_all=true",
            lines
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let replaced_count = if args.replace_all { occurrences } else { 1 };
    let updated = if args.replace_all {
        original.replace(&old, &new)
    } else {
        original.replacen(&old, &new, 1)
    };

    let existing = Some(decoded);
    let path_for_write = path.clone();
    tokio::task::spawn_blocking(move || {
        util::write_text_file(&path_for_write, &updated, existing.as_ref())
    })
    .await
    .context("写入文件任务失败")??;

    Ok(vec![Part::text(format!(
        "已修改 {display}，替换 {replaced_count} 处"
    ))])
}

fn match_lines(text: &str, needle: &str, limit: usize) -> Vec<usize> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    while let Some(pos) = text[start..].find(needle) {
        let absolute = start + pos;
        let line = text[..absolute].bytes().filter(|b| *b == b'\n').count() + 1;
        lines.push(line);
        if lines.len() >= limit {
            break;
        }
        start = absolute + needle.len().max(1);
        if start >= text.len() {
            break;
        }
    }
    lines
}
