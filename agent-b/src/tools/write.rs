use super::{ToolContext, parse_args, schema};
use crate::model::{Part, ToolCall, ToolDef};
use crate::util;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;

const MAX_WRITE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Deserialize)]
struct Args {
    path: String,
    content: String,
}

pub fn definition() -> ToolDef {
    ToolDef {
        name: "Write".to_string(),
        description: "Create or overwrite a text file. Creates parent directories. Existing UTF-8/UTF-16/GB18030 encoding, BOM and line endings are preserved when the file already exists.".to_string(),
        parameters: schema(
            json!({
                "path": {
                    "type": "string",
                    "description": "File path, relative to the working directory or absolute."
                },
                "content": {
                    "type": "string",
                    "description": "Complete file content."
                }
            }),
            &["path", "content"],
        ),
    }
}

pub async fn run(call: &ToolCall, ctx: &ToolContext) -> Result<Vec<Part>> {
    let args: Args = parse_args(call)?;
    if args.path.trim().is_empty() {
        bail!("path 不能为空");
    }
    if args.content.len() > MAX_WRITE_BYTES {
        bail!(
            "写入内容过大: {}，上限 {}",
            util::human_bytes(args.content.len() as u64),
            util::human_bytes(MAX_WRITE_BYTES as u64)
        );
    }
    let path = util::resolve_path(&ctx.cwd, &args.path);
    let display = util::display_path(&ctx.cwd, &path);
    if path.exists() && path.is_dir() {
        bail!("目标是目录，不能写入: {display}");
    }

    let existing = if path.exists() {
        let path_for_read = path.clone();
        let decoded = tokio::task::spawn_blocking(move || util::read_text_file(&path_for_read))
            .await
            .context("读取现有文件任务失败")??;
        Some(decoded)
    } else {
        None
    };
    let existing_for_write = existing.clone();
    let path_for_write = path.clone();
    let content = args.content;
    let byte_len = content.len();
    tokio::task::spawn_blocking(move || {
        util::write_text_file(&path_for_write, &content, existing_for_write.as_ref())
    })
    .await
    .context("写入文件任务失败")??;

    Ok(vec![Part::text(format!(
        "已写入 {display}（{} 字节）",
        byte_len
    ))])
}
