use super::{ToolContext, parse_args, schema};
use crate::model::{Part, ToolCall, ToolDef};
use crate::util;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

#[derive(Deserialize)]
struct Args {
    command: String,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    workdir: Option<String>,
}

pub fn definition() -> ToolDef {
    ToolDef {
        name: "Shell".to_string(),
        description: "Run a shell command. Uses PowerShell on Windows and bash on Unix. Returns exit code, stdout and stderr. Output is capped; timeouts and cancellation kill the process tree on Windows.".to_string(),
        parameters: schema(
            json!({
                "command": {
                    "type": "string",
                    "description": "Command to execute."
                },
                "timeout_ms": {
                    "type": "integer",
                    "description": "Timeout in milliseconds. Defaults to core.shell_timeout_ms, capped at 10 minutes."
                },
                "workdir": {
                    "type": "string",
                    "description": "Working directory. Defaults to the session working directory."
                }
            }),
            &["command"],
        ),
    }
}

enum WaitOutcome {
    Exited(std::io::Result<std::process::ExitStatus>),
    TimedOut,
    Cancelled,
}

pub async fn run(call: &ToolCall, ctx: &ToolContext) -> Result<Vec<Part>> {
    let args: Args = parse_args(call)?;
    if args.command.trim().is_empty() {
        bail!("command 不能为空");
    }
    let workdir = match &args.workdir {
        Some(dir) => util::resolve_path(&ctx.cwd, dir),
        None => ctx.cwd.clone(),
    };
    if !workdir.is_dir() {
        bail!("工作目录不存在或不是目录: {}", workdir.display());
    }
    let timeout_ms = args
        .timeout_ms
        .unwrap_or(ctx.shell_timeout.as_millis() as u64)
        .clamp(1_000, 600_000);

    let mut command = shell_command(&args.command);
    command
        .current_dir(&workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = command
        .spawn()
        .with_context(|| format!("启动命令失败: {}", args.command))?;
    let stdout = child.stdout.take().context("无法捕获命令标准输出")?;
    let stderr = child.stderr.take().context("无法捕获命令错误输出")?;
    let cap = ctx.output_bytes;
    let mut out_task = tokio::spawn(read_capped(stdout, cap));
    let mut err_task = tokio::spawn(read_capped(stderr, cap));

    let outcome = {
        let wait = child.wait();
        tokio::pin!(wait);
        tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => WaitOutcome::Cancelled,
            _ = tokio::time::sleep(Duration::from_millis(timeout_ms)) => WaitOutcome::TimedOut,
            result = &mut wait => WaitOutcome::Exited(result),
        }
    };

    if matches!(outcome, WaitOutcome::TimedOut | WaitOutcome::Cancelled) {
        kill_tree(&mut child).await;
    }

    let (stdout_bytes, stdout_total, stdout_truncated) =
        join_reader(&mut out_task, "标准输出").await;
    let (stderr_bytes, stderr_total, stderr_truncated) =
        join_reader(&mut err_task, "错误输出").await;

    let stdout_text = util::decode_console(&stdout_bytes);
    let stderr_text = util::decode_console(&stderr_bytes);

    let (header, is_error) = match outcome {
        WaitOutcome::Exited(Ok(status)) => {
            let code = status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".to_string());
            (format!("exit_code: {code}"), false)
        }
        WaitOutcome::Exited(Err(error)) => (format!("exit_code: wait_error ({error})"), true),
        WaitOutcome::TimedOut => (format!("exit_code: timeout ({timeout_ms} ms)"), true),
        WaitOutcome::Cancelled => ("exit_code: cancelled".to_string(), true),
    };

    let mut output = String::new();
    output.push_str(&header);
    output.push_str("\nstdout:\n");
    if stdout_text.is_empty() {
        output.push_str("(empty)\n");
    } else {
        output.push_str(&stdout_text);
        if !stdout_text.ends_with('\n') {
            output.push('\n');
        }
    }
    if stdout_truncated {
        output.push_str(&format!(
            "[stdout 已截断：总输出 {}，上限 {}]\n",
            util::human_bytes(stdout_total),
            util::human_bytes(cap as u64)
        ));
    }
    output.push_str("stderr:\n");
    if stderr_text.is_empty() {
        output.push_str("(empty)\n");
    } else {
        output.push_str(&stderr_text);
        if !stderr_text.ends_with('\n') {
            output.push('\n');
        }
    }
    if stderr_truncated {
        output.push_str(&format!(
            "[stderr 已截断：总输出 {}，上限 {}]\n",
            util::human_bytes(stderr_total),
            util::human_bytes(cap as u64)
        ));
    }

    let (output, _) = util::truncate_bytes(&output, cap * 2 + 1024);
    if is_error {
        bail!("{output}");
    }
    Ok(vec![Part::text(output)])
}

fn shell_command(script: &str) -> Command {
    #[cfg(windows)]
    {
        let mut command = Command::new("powershell.exe");
        command.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
        ]);
        command.arg(script);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = Command::new("bash");
        command.arg("-lc").arg(script);
        command
    }
}

async fn read_capped<R: AsyncRead + Unpin>(mut reader: R, cap: usize) -> (Vec<u8>, u64, bool) {
    let mut buffer = [0u8; 8192];
    let mut output = Vec::new();
    let mut total = 0u64;
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => break,
            Ok(n) => {
                total += n as u64;
                if output.len() < cap {
                    let remaining = cap - output.len();
                    let take = remaining.min(n);
                    output.extend_from_slice(&buffer[..take]);
                }
            }
            Err(_) => break,
        }
    }
    (output, total, total > cap as u64)
}

async fn join_reader(
    handle: &mut tokio::task::JoinHandle<(Vec<u8>, u64, bool)>,
    label: &str,
) -> (Vec<u8>, u64, bool) {
    match tokio::time::timeout(Duration::from_secs(5), &mut *handle).await {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => (
            format!("[{label}读取任务失败: {error}]").into_bytes(),
            0,
            false,
        ),
        Err(_) => {
            handle.abort();
            (format!("[{label}读取超时]").into_bytes(), 0, false)
        }
    }
}

async fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}
