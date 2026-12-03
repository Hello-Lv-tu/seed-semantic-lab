use super::{ToolContext, parse_args, schema};
use crate::model::{Part, ToolCall, ToolDef};
use crate::util;
use anyhow::{Context, Result, bail};
use globset::GlobBuilder;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::json;
use std::io;
use std::path::{Path, PathBuf};

const MAX_MATCHES: usize = 500;

#[derive(Deserialize)]
struct Args {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    glob: Option<String>,
    #[serde(default)]
    case_insensitive: bool,
    #[serde(default)]
    fixed_strings: bool,
}

pub fn definition() -> ToolDef {
    ToolDef {
        name: "Grep".to_string(),
        description: "Search file contents with ripgrep's engine. Respects .gitignore, returns path:line matches, and truncates large result sets.".to_string(),
        parameters: schema(
            json!({
                "pattern": {
                    "type": "string",
                    "description": "Regular expression, or a literal string when fixed_strings is true."
                },
                "path": {
                    "type": "string",
                    "description": "File or directory to search. Defaults to the working directory."
                },
                "glob": {
                    "type": "string",
                    "description": "Optional glob filter, for example **/*.rs."
                },
                "case_insensitive": {
                    "type": "boolean",
                    "description": "Case-insensitive matching."
                },
                "fixed_strings": {
                    "type": "boolean",
                    "description": "Treat pattern as a literal string instead of a regex."
                }
            }),
            &["pattern"],
        ),
    }
}

pub async fn run(call: &ToolCall, ctx: &ToolContext) -> Result<Vec<Part>> {
    let args: Args = parse_args(call)?;
    if args.pattern.is_empty() {
        bail!("pattern 不能为空");
    }
    let root = util::resolve_path(&ctx.cwd, args.path.as_deref().unwrap_or("."));
    if !root.exists() {
        bail!("搜索路径不存在: {}", util::display_path(&ctx.cwd, &root));
    }

    let matcher = {
        let mut builder = RegexMatcherBuilder::new();
        builder
            .case_insensitive(args.case_insensitive)
            .fixed_strings(args.fixed_strings);
        builder
            .build(&args.pattern)
            .with_context(|| format!("无效的正则表达式: {}", args.pattern))?
    };
    let glob_matcher = if let Some(pattern) = &args.glob {
        Some(
            GlobBuilder::new(pattern)
                .literal_separator(false)
                .build()
                .with_context(|| format!("无效的 glob: {pattern}"))?
                .compile_matcher(),
        )
    } else {
        None
    };

    let mut searcher = SearcherBuilder::new().line_number(true).build();
    let mut state = SearchState {
        output: String::new(),
        matches: 0,
        truncated: false,
    };

    if root.is_file() {
        if let Some(glob) = &glob_matcher {
            let name = root.file_name().map(|n| n.to_string_lossy().to_string());
            let relative = root.to_string_lossy().replace('\\', "/");
            if !glob.is_match(&relative) && !name.is_some_and(|n| glob.is_match(n)) {
                return Ok(vec![Part::text(format!("没有找到匹配: {}", args.pattern))]);
            }
        }
        search_file(
            &mut searcher,
            &matcher,
            &root,
            &ctx.cwd,
            &mut state,
            ctx.output_bytes,
        )?;
    } else {
        let walker = WalkBuilder::new(&root)
            .hidden(false)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .follow_links(false)
            .build();
        for entry in walker {
            if ctx.cancel.is_cancelled() {
                bail!("Grep 已取消");
            }
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.into_path();
            if let Some(glob) = &glob_matcher {
                let relative = path.strip_prefix(&root).unwrap_or(&path);
                let normalized = relative.to_string_lossy().replace('\\', "/");
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                if !glob.is_match(&normalized) && !glob.is_match(&name) {
                    continue;
                }
            }
            search_file(
                &mut searcher,
                &matcher,
                &path,
                &ctx.cwd,
                &mut state,
                ctx.output_bytes,
            )?;
            if state.truncated {
                break;
            }
        }
    }

    if state.matches == 0 {
        return Ok(vec![Part::text(format!("没有找到匹配: {}", args.pattern))]);
    }
    if state.truncated {
        state.output.push_str(&format!(
            "\n… [结果已截断：达到 {} 条匹配或输出大小上限]",
            MAX_MATCHES
        ));
    }
    Ok(vec![Part::text(state.output)])
}

struct SearchState {
    output: String,
    matches: usize,
    truncated: bool,
}

fn search_file(
    searcher: &mut Searcher,
    matcher: &grep_regex::RegexMatcher,
    path: &Path,
    cwd: &Path,
    state: &mut SearchState,
    output_bytes: usize,
) -> Result<()> {
    if state.truncated {
        return Ok(());
    }
    let mut sink = CollectSink {
        cwd: cwd.to_path_buf(),
        path: path.to_path_buf(),
        output: std::mem::take(&mut state.output),
        match_count: state.matches,
        max_matches: MAX_MATCHES,
        output_bytes,
        truncated: false,
    };
    let result = searcher.search_path(matcher, path, &mut sink);
    state.output = std::mem::take(&mut sink.output);
    state.matches = sink.match_count;
    if sink.truncated {
        state.truncated = true;
    }
    result.with_context(|| format!("搜索文件失败: {}", path.display()))?;
    Ok(())
}

struct CollectSink {
    cwd: PathBuf,
    path: PathBuf,
    output: String,
    match_count: usize,
    max_matches: usize,
    output_bytes: usize,
    truncated: bool,
}

impl Sink for CollectSink {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, io::Error> {
        if self.match_count >= self.max_matches || self.output.len() >= self.output_bytes {
            self.truncated = true;
            return Ok(false);
        }
        let text = String::from_utf8_lossy(mat.bytes());
        let line = text.trim_end_matches(['\r', '\n']);
        let line = if line.len() > 2_000 {
            util::truncate_chars(line, 1_000)
        } else {
            line.to_string()
        };
        let display = util::display_path(&self.cwd, &self.path);
        let number = mat.line_number().unwrap_or(0);
        let formatted = format!("{display}:{number}: {line}\n");
        if self.output.len() + formatted.len() > self.output_bytes {
            self.truncated = true;
            return Ok(false);
        }
        self.output.push_str(&formatted);
        self.match_count += 1;
        Ok(true)
    }
}
