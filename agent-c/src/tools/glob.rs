use super::{ToolContext, parse_args, schema};
use crate::model::{Part, ToolCall, ToolDef};
use crate::util;
use anyhow::{Context, Result, bail};
use globset::GlobBuilder;
use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Args {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    max_results: Option<usize>,
}

pub fn definition() -> ToolDef {
    ToolDef {
        name: "Glob".to_string(),
        description: "Find files by glob pattern, respecting .gitignore. Returns paths relative to the working directory.".to_string(),
        parameters: schema(
            json!({
                "pattern": {
                    "type": "string",
                    "description": "Glob pattern, for example **/*.rs or src/*.toml."
                },
                "path": {
                    "type": "string",
                    "description": "Directory to search. Defaults to the working directory."
                },
                "max_results": {
                    "type": "integer",
                    "description": "Maximum number of paths to return. Default 200, max 1000."
                }
            }),
            &["pattern"],
        ),
    }
}

pub async fn run(call: &ToolCall, ctx: &ToolContext) -> Result<Vec<Part>> {
    let args: Args = parse_args(call)?;
    if args.pattern.trim().is_empty() {
        bail!("pattern 不能为空");
    }
    let root = util::resolve_path(&ctx.cwd, args.path.as_deref().unwrap_or("."));
    if !root.exists() {
        bail!("路径不存在: {}", util::display_path(&ctx.cwd, &root));
    }
    let limit = args.max_results.unwrap_or(200).clamp(1, 1000);
    let matcher = GlobBuilder::new(&args.pattern)
        .literal_separator(false)
        .build()
        .with_context(|| format!("无效的 glob: {}", args.pattern))?
        .compile_matcher();

    if root.is_file() {
        let name = root.file_name().map(|n| n.to_string_lossy().to_string());
        let relative = root.to_string_lossy().replace('\\', "/");
        if matcher.is_match(&relative) || name.is_some_and(|n| matcher.is_match(n)) {
            return Ok(vec![Part::text(util::display_path(&ctx.cwd, &root))]);
        }
        return Ok(vec![Part::text(format!("没有文件匹配: {}", args.pattern))]);
    }

    let mut matches = Vec::new();
    let mut truncated = false;
    let walker = WalkBuilder::new(&root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .follow_links(false)
        .build();
    for entry in walker {
        if ctx.cancel.is_cancelled() {
            bail!("Glob 已取消");
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.into_path();
        let relative = path.strip_prefix(&root).unwrap_or(&path);
        let normalized = relative.to_string_lossy().replace('\\', "/");
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if matcher.is_match(&normalized) || matcher.is_match(&name) {
            matches.push(util::display_path(&ctx.cwd, &path));
            if matches.len() >= limit {
                truncated = true;
                break;
            }
        }
    }
    matches.sort();
    matches.dedup();
    if matches.is_empty() {
        return Ok(vec![Part::text(format!("没有文件匹配: {}", args.pattern))]);
    }
    let mut output = matches.join("\n");
    if truncated {
        output.push_str(&format!("\n… [达到 {} 个结果上限，列表已截断]", limit));
    }
    Ok(vec![Part::text(output)])
}
