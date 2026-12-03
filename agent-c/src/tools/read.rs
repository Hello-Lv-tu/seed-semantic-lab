use super::{ToolContext, parse_args, schema};
use crate::attachment;
use crate::model::{Part, ToolCall, ToolDef};
use crate::util;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;
use tokio::io::AsyncReadExt;

const MAX_TEXT_BYTES: u64 = 16 * 1024 * 1024;
const HEAD_BYTES: usize = 4096;

#[derive(Deserialize)]
struct Args {
    path: String,
    #[serde(default)]
    offset: Option<u64>,
    #[serde(default)]
    limit: Option<u64>,
}

pub fn definition() -> ToolDef {
    ToolDef {
        name: "Read".to_string(),
        description: "Read a text file or an image. Returns numbered lines for text. Use offset/limit for large files. Images are returned as native image content when the model supports it.".to_string(),
        parameters: schema(
            json!({
                "path": {
                    "type": "string",
                    "description": "File path, relative to the working directory or absolute."
                },
                "offset": {
                    "type": "integer",
                    "description": "1-based line number to start reading. Default 1."
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of lines to return. Defaults to the configured read limit."
                }
            }),
            &["path"],
        ),
    }
}

pub async fn run(call: &ToolCall, ctx: &ToolContext) -> Result<Vec<Part>> {
    let args: Args = parse_args(call)?;
    if args.path.trim().is_empty() {
        bail!("path 不能为空");
    }
    let path = util::resolve_path(&ctx.cwd, &args.path);
    let display = util::display_path(&ctx.cwd, &path);
    let metadata = tokio::fs::metadata(&path)
        .await
        .with_context(|| format!("文件不存在或无法访问: {display}"))?;
    if !metadata.is_file() {
        bail!("不是文件: {display}");
    }

    let mime = detect_file_mime(&path).await?;
    if let Some(mime) = &mime
        && mime.starts_with("image/")
    {
        if !ctx.supports_images {
            bail!(
                "`{display}` 是图片（{mime}），但当前模型未启用图片输入。请改用文字描述或换用支持图片的模型"
            );
        }
        if metadata.len() > ctx.attachments.max_bytes() {
            bail!(
                "图片过大: {display}（{}，上限 {} 字节）",
                util::human_bytes(metadata.len()),
                ctx.attachments.max_bytes()
            );
        }
        let bytes = tokio::fs::read(&path)
            .await
            .with_context(|| format!("读取图片失败: {display}"))?;
        let name = path.file_name().map(|n| n.to_string_lossy().to_string());
        let part = ctx
            .attachments
            .save_bytes(&ctx.session_id, bytes, mime.clone(), name)
            .await?;
        return Ok(vec![part]);
    }

    if metadata.len() > MAX_TEXT_BYTES {
        bail!(
            "文本文件过大: {display}（{}，上限 {}）。请先缩小文件或使用 Shell 分段读取",
            util::human_bytes(metadata.len()),
            util::human_bytes(MAX_TEXT_BYTES)
        );
    }

    let path_for_read = path.clone();
    let decoded = tokio::task::spawn_blocking(move || util::read_text_file(&path_for_read))
        .await
        .context("读取文件任务失败")??;

    let total_lines = decoded.text.lines().count();
    if total_lines == 0 {
        return Ok(vec![Part::text(format!("{display} 是空文件"))]);
    }
    let offset = args.offset.unwrap_or(1);
    if offset == 0 {
        bail!("offset 从 1 开始");
    }
    let offset_usize = offset as usize;
    if offset_usize > total_lines {
        bail!("offset {offset} 超出文件行数（共 {total_lines} 行）");
    }
    let limit = args
        .limit
        .unwrap_or(ctx.max_read_lines as u64)
        .clamp(1, 10_000) as usize;
    let start = offset_usize - 1;
    let end = (start + limit).min(total_lines);

    let mut output = String::new();
    let mut bytes_used = 0usize;
    let mut written = 0usize;
    for (index, line) in decoded
        .text
        .lines()
        .enumerate()
        .skip(start)
        .take(end - start)
    {
        let mut line = line.to_string();
        if line.len() > 8_000 {
            line = util::truncate_chars(&line, 4_000);
        }
        let formatted = format!("{:>6}\t{}\n", index + 1, line);
        if bytes_used + formatted.len() > ctx.output_bytes {
            break;
        }
        bytes_used += formatted.len();
        output.push_str(&formatted);
        written += 1;
    }

    if written == 0 {
        bail!(
            "输出超过配置的 {} 字节上限，无法返回任何一行",
            ctx.output_bytes
        );
    }
    let shown_end = start + written;
    if shown_end < total_lines {
        output.push_str(&format!(
            "\n… [显示第 {}-{} 行，共 {} 行；继续读取请使用 offset={}]",
            start + 1,
            shown_end,
            total_lines,
            shown_end + 1
        ));
    }

    Ok(vec![Part::text(output)])
}

async fn detect_file_mime(path: &Path) -> Result<Option<String>> {
    let mut file = tokio::fs::File::open(path)
        .await
        .with_context(|| format!("打开文件失败: {}", path.display()))?;
    let mut buffer = vec![0u8; HEAD_BYTES];
    let read = file
        .read(&mut buffer)
        .await
        .with_context(|| format!("读取文件头失败: {}", path.display()))?;
    Ok(attachment::detect_mime(&buffer[..read], path))
}
