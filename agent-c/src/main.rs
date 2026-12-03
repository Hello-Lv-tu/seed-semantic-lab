use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use seed::agent::{AgentHandle, Command};
use seed::attachment::AttachmentStore;
use seed::config::{Config, Paths};
use seed::context;
use seed::events::{AgentEvent, AgentEventKind, AgentStatus, TurnFinishReason};
use seed::model::{Part, Usage, parts_text};
use seed::runtime::AgentRegistry;
use seed::session::{SessionRecord, SessionStore, StoredEvent};
use seed::util;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "seed",
    version,
    about = "Seed: a lightweight local-first coding agent"
)]
struct Cli {
    #[arg(long, global = true, help = "配置文件路径")]
    config: Option<PathBuf>,
    #[arg(long, global = true, help = "Seed 数据目录，默认 ~/.seed")]
    home: Option<PathBuf>,
    #[arg(long, global = true, help = "日志级别，例如 warn/info/debug")]
    log: Option<String>,
    #[command(subcommand)]
    command: Option<CliCommand>,
}

#[derive(Subcommand)]
enum CliCommand {
    #[command(about = "交互式多轮会话")]
    Chat(ChatArgs),
    #[command(about = "单次非交互请求")]
    Run(RunArgs),
    #[command(about = "列出会话")]
    Sessions(SessionsArgs),
    #[command(about = "查看会话的上下文、工具和 Token 统计")]
    Inspect(InspectArgs),
    #[command(about = "列出模型配置")]
    Models,
    #[command(about = "打印已脱敏的配置")]
    Config,
    #[command(about = "初始化配置与数据目录")]
    Init,
}

#[derive(Args, Default)]
struct ChatArgs {
    #[arg(long, help = "使用指定模型配置创建新会话")]
    model: Option<String>,
    #[arg(long, help = "工作目录，默认当前目录")]
    cwd: Option<PathBuf>,
    #[arg(long, help = "恢复指定会话")]
    session: Option<String>,
}

#[derive(Args)]
struct RunArgs {
    #[arg(
        trailing_var_arg = true,
        allow_hyphen_values = true,
        help = "提示词；省略时从 stdin 读取"
    )]
    prompt: Vec<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    session: Option<String>,
    #[arg(long, help = "以 JSON Lines 输出事件")]
    json: bool,
}

#[derive(Args)]
struct SessionsArgs {
    #[arg(long, default_value_t = 30)]
    limit: usize,
}

#[derive(Args)]
struct InspectArgs {
    #[arg(help = "会话 ID 或前缀；省略时使用最近会话")]
    session: Option<String>,
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    match run_main(cli) {
        Ok(code) => std::process::ExitCode::from(code),
        Err(error) => {
            eprintln!("seed: error: {error:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run_main(cli: Cli) -> Result<u8> {
    let paths = Paths::resolve(cli.config.clone(), cli.home.clone())?;
    let config = Config::load(&paths.config)?;
    init_tracing(cli.log.as_deref().unwrap_or(&config.core.log));
    let command = cli.command.unwrap_or(CliCommand::Chat(ChatArgs::default()));
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all();
    if config.core.thread_count > 0 {
        builder.worker_threads(config.core.thread_count);
    }
    let runtime = builder.build().context("创建 Tokio 运行时失败")?;
    runtime.block_on(dispatch(command, paths, config))
}

async fn dispatch(command: CliCommand, paths: Paths, config: Config) -> Result<u8> {
    match command {
        CliCommand::Chat(args) => run_chat(args, paths, config).await.map(|_| 0),
        CliCommand::Run(args) => run_once(args, paths, config).await,
        CliCommand::Sessions(args) => list_sessions(args, &paths).await.map(|_| 0),
        CliCommand::Inspect(args) => inspect_session(args, &paths).await.map(|_| 0),
        CliCommand::Models => {
            for model in &config.models {
                let default_marker = config
                    .defaults
                    .model
                    .as_deref()
                    .is_some_and(|name| name == model.name);
                println!(
                    "{} {}  protocol={} model={} context={} images={} base_url={}",
                    if default_marker { "*" } else { " " },
                    model.name,
                    model.protocol.label(),
                    model.model,
                    model.context_window,
                    if model.supports_images { "yes" } else { "no" },
                    model.base_url
                );
            }
            Ok(0)
        }
        CliCommand::Config => {
            println!("# {}", paths.config.display());
            print!("{}", config.redacted_toml()?);
            Ok(0)
        }
        CliCommand::Init => {
            println!("配置: {}", paths.config.display());
            println!("数据库: {}", paths.db.display());
            println!("附件: {}", paths.attachments.display());
            println!("已就绪。编辑配置中的 [[models]] 并设置 API Key 环境变量。");
            Ok(0)
        }
    }
}

fn init_tracing(filter: &str) {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| filter.to_string());
    let env_filter = EnvFilter::try_new(&filter).unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(std::io::stderr)
        .try_init();
}

async fn open_runtime(paths: &Paths, config: Config) -> Result<(AgentRegistry, Arc<Config>)> {
    let store = SessionStore::open(&paths.db).await?;
    let attachments = Arc::new(AttachmentStore::new(paths.attachments.clone())?);
    let config = Arc::new(config);
    let registry = AgentRegistry::new(store, attachments, config.clone());
    Ok((registry, config))
}

fn resolve_cwd(cwd: Option<PathBuf>) -> Result<PathBuf> {
    let cwd = match cwd {
        Some(cwd) => {
            if cwd.is_absolute() {
                cwd
            } else {
                std::env::current_dir()?.join(cwd)
            }
        }
        None => std::env::current_dir()?,
    };
    if !cwd.is_dir() {
        bail!("工作目录不存在或不是目录: {}", cwd.display());
    }
    Ok(cwd)
}

async fn run_once(args: RunArgs, paths: Paths, config: Config) -> Result<u8> {
    let prompt = if args.prompt.is_empty() {
        if std::io::stdin().is_terminal() {
            bail!("请提供提示词，或通过管道传入 stdin");
        }
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .context("读取 stdin 失败")?;
        text.trim().to_string()
    } else {
        args.prompt.join(" ")
    };
    if prompt.trim().is_empty() {
        bail!("提示词为空");
    }

    let (mut registry, config) = open_runtime(&paths, config).await?;
    let cwd = resolve_cwd(args.cwd)?;
    let handle = if let Some(session_id) = &args.session {
        if args.model.is_some() {
            bail!("--session 与 --model 不能同时使用；恢复会话必须使用原模型");
        }
        let session_id = resolve_session_id(registry.store.as_ref(), session_id).await?;
        registry.resume(&session_id).await?
    } else {
        registry.spawn_new(cwd, args.model.as_deref(), None).await?
    };
    let mut events = handle.subscribe();
    let session_id = handle.session_id.clone();
    handle
        .send(Command::Input {
            parts: vec![Part::text(prompt)],
        })
        .await?;

    let mut state = RenderState::default();
    let mut exit = 1u8;
    loop {
        match events.recv().await {
            Ok(event) => {
                if let Some(finished) = render_event(&event, args.json, false, &mut state) {
                    exit = match finished.0 {
                        TurnFinishReason::Completed => 0,
                        TurnFinishReason::Stopped => 2,
                        TurnFinishReason::Error | TurnFinishReason::Interrupted => 1,
                    };
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
    if !args.json {
        eprintln!("session: {session_id}");
        eprintln!(
            "profile: {}",
            config
                .model(&handle.profile)
                .map(|m| m.name.as_str())
                .unwrap_or(&handle.profile)
        );
    }
    Ok(exit)
}

async fn run_chat(args: ChatArgs, paths: Paths, config: Config) -> Result<()> {
    let (mut registry, config) = open_runtime(&paths, config).await?;
    let cwd = resolve_cwd(args.cwd)?;
    let default_model = config
        .defaults
        .model
        .clone()
        .unwrap_or_else(|| config.models[0].name.clone());
    let handle = if let Some(session_id) = &args.session {
        let session_id = resolve_session_id(registry.store.as_ref(), session_id).await?;
        registry.resume(&session_id).await?
    } else {
        registry
            .spawn_new(cwd.clone(), args.model.as_deref(), None)
            .await?
    };

    let mut chat = ChatState {
        registry,
        current: handle.clone(),
        events: handle.subscribe(),
        cwd,
        default_model,
        pending_parts: Vec::new(),
        paste: None,
        config,
        render: RenderState::default(),
    };
    println!(
        "Seed 会话 {}（{}）",
        util::short_id(&handle.session_id),
        handle.profile
    );
    println!("输入 /help 查看命令；运行中直接输入会排队，/steer 立即引导，/stop 停止。");
    print_recent_history(chat.registry.store.as_ref(), &chat.current.session_id, 6).await?;
    print_prompt(&chat.current);

    let mut input = spawn_stdin_reader();
    let mut signals = spawn_ctrl_c_listener();
    loop {
        tokio::select! {
            line = input.recv() => {
                let Some(line) = line else { break };
                match chat.handle_line(line).await {
                    Ok(result) => {
                        if result.quit {
                            break;
                        }
                        if !result.submitted && chat.current.status() == AgentStatus::Idle {
                            print_prompt(&chat.current);
                        }
                    }
                    Err(error) => {
                        println!("[error] {error:#}");
                        print_prompt(&chat.current);
                    }
                }
            }
            event = chat.events.recv() => {
                match event {
                    Ok(event) => {
                        if let Some(_finished) = render_event(&event, false, true, &mut chat.render) {
                            print_prompt(&chat.current);
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = signals.recv() => {
                if chat.current.is_running() {
                    let _ = chat.current.send(Command::Stop).await;
                    println!("\n[stop] 已请求停止");
                } else {
                    println!("\n[stop] 当前没有运行中的任务");
                    print_prompt(&chat.current);
                }
            }
        }
    }
    chat.registry.stop_all().await;
    Ok(())
}

struct ChatState {
    registry: AgentRegistry,
    current: AgentHandle,
    events: broadcast::Receiver<AgentEvent>,
    cwd: PathBuf,
    default_model: String,
    pending_parts: Vec<Part>,
    paste: Option<String>,
    config: Arc<Config>,
    render: RenderState,
}

struct LineResult {
    submitted: bool,
    quit: bool,
}

impl ChatState {
    async fn handle_line(&mut self, line: String) -> Result<LineResult> {
        if self.paste.is_some() {
            if line.trim() == "." {
                let text = self.paste.take().unwrap_or_default();
                if !text.trim().is_empty() {
                    self.submit_text(text).await?;
                    return Ok(LineResult {
                        submitted: true,
                        quit: false,
                    });
                }
                println!("[paste] 已取消空粘贴");
                return Ok(LineResult {
                    submitted: false,
                    quit: false,
                });
            }
            if let Some(buffer) = &mut self.paste {
                if !buffer.is_empty() {
                    buffer.push('\n');
                }
                buffer.push_str(&line);
            }
            return Ok(LineResult {
                submitted: false,
                quit: false,
            });
        }

        if line.trim().is_empty() {
            return Ok(LineResult {
                submitted: false,
                quit: false,
            });
        }

        let input = line.trim_start();
        if let Some(rest) = input.strip_prefix('/') {
            let (command, args) = rest
                .split_once(char::is_whitespace)
                .map(|(c, a)| (c, a.trim()))
                .unwrap_or((rest, ""));
            return self.handle_command(command, args).await;
        }

        self.submit_text(line).await?;
        Ok(LineResult {
            submitted: true,
            quit: false,
        })
    }

    async fn submit_text(&mut self, text: String) -> Result<()> {
        let mut parts = std::mem::take(&mut self.pending_parts);
        if !text.is_empty() {
            parts.push(Part::text(text));
        }
        if parts.is_empty() {
            return Ok(());
        }
        self.current.send(Command::Input { parts }).await
    }

    async fn handle_command(&mut self, command: &str, args: &str) -> Result<LineResult> {
        match command {
            "help" => {
                print_help();
            }
            "quit" | "exit" => {
                self.current.send(Command::Shutdown).await.ok();
                return Ok(LineResult {
                    submitted: false,
                    quit: true,
                });
            }
            "new" => {
                let title = (!args.is_empty()).then(|| args.to_string());
                let handle = self
                    .registry
                    .spawn_new(self.cwd.clone(), Some(&self.default_model), title)
                    .await?;
                self.switch_to(handle).await?;
            }
            "sessions" => {
                list_sessions_plain(self.registry.store.as_ref(), 30).await?;
            }
            "resume" => {
                if args.is_empty() {
                    bail!("用法: /resume <会话 ID 或前缀>");
                }
                let session_id = resolve_session_id(self.registry.store.as_ref(), args).await?;
                let handle = self.registry.resume(&session_id).await?;
                self.switch_to(handle).await?;
            }
            "agents" => {
                let infos = self.registry.infos().await?;
                for info in infos {
                    let marker = if info.session_id == self.current.session_id {
                        "*"
                    } else {
                        " "
                    };
                    println!(
                        "{} {}  session={}  kind={}  status={}  profile={}  {}",
                        marker,
                        util::short_id(&info.agent_id),
                        util::short_id(&info.session_id),
                        info.kind,
                        info.status.label(),
                        info.profile,
                        info.title
                    );
                }
            }
            "switch" => {
                let handle = self
                    .registry
                    .get(args)
                    .with_context(|| format!("找不到 Agent 或会话: {args}"))?;
                self.switch_to(handle).await?;
            }
            "duplex" => {
                let session = self
                    .registry
                    .store
                    .get_session(&self.current.session_id)
                    .await?
                    .context("当前会话不存在")?;
                let target = if session.kind == "duplex" {
                    session
                        .observer_session
                        .clone()
                        .unwrap_or_else(|| session.id.clone())
                } else {
                    session.id.clone()
                };
                let profile = (!args.is_empty()).then_some(args);
                let handle = self.registry.spawn_duplex(&target, profile).await?;
                self.switch_to(handle).await?;
            }
            "main" => {
                let handle = if let Some(handle) = self.registry.last_main() {
                    handle
                } else {
                    self.registry
                        .spawn_new(self.cwd.clone(), Some(&self.default_model), None)
                        .await?
                };
                self.switch_to(handle).await?;
            }
            "steer" => {
                if args.is_empty() {
                    bail!("用法: /steer <要立即发送的消息>");
                }
                let mut parts = std::mem::take(&mut self.pending_parts);
                parts.push(Part::text(args.to_string()));
                self.current.send(Command::Steer { parts }).await?;
                println!("[steer] 已请求立即引导");
                return Ok(LineResult {
                    submitted: true,
                    quit: false,
                });
            }
            "stop" => {
                self.current.send(Command::Stop).await?;
                return Ok(LineResult {
                    submitted: true,
                    quit: false,
                });
            }
            "status" => {
                let session = self
                    .registry
                    .store
                    .get_session(&self.current.session_id)
                    .await?
                    .context("会话不存在")?;
                println!(
                    "agent={} session={} kind={} profile={} status={} title={}",
                    util::short_id(&self.current.id),
                    util::short_id(&session.id),
                    session.kind,
                    self.current.profile,
                    self.current.status().label(),
                    session.title
                );
            }
            "inspect" => {
                let session = self
                    .registry
                    .store
                    .get_session(&self.current.session_id)
                    .await?
                    .context("当前会话不存在")?;
                let profile = self
                    .config
                    .model(&session.profile)
                    .with_context(|| format!("模型配置 `{}` 不存在", session.profile))?;
                let report =
                    context::inspection_report(self.registry.store.as_ref(), profile, &session)
                        .await?;
                println!("{report}");
            }
            "model" => {
                if args.is_empty() {
                    for model in &self.config.models {
                        println!(
                            "{} {}  {} / {}",
                            if model.name == self.default_model {
                                "*"
                            } else {
                                " "
                            },
                            model.name,
                            model.protocol.label(),
                            model.model
                        );
                    }
                } else {
                    self.config.model(args)?;
                    self.default_model = args.to_string();
                    println!("[model] 新会话将使用 `{args}`；当前会话保持不变");
                }
            }
            "image" | "file" => {
                if args.is_empty() {
                    bail!("用法: /{command} <路径>");
                }
                let path = util::resolve_path(&self.cwd, unquote(args));
                let part = self
                    .registry
                    .attachments
                    .import_path(&self.current.session_id, &path, command == "image")
                    .await?;
                println!("[attach] {}", part.summary());
                self.pending_parts.push(part);
            }
            "paste" => {
                self.paste = Some(String::new());
                println!("[paste] 粘贴多行内容，最后单独输入一行 . 结束");
            }
            "" => {}
            other => println!("[help] 未知命令 /{other}，输入 /help 查看可用命令"),
        }
        Ok(LineResult {
            submitted: false,
            quit: false,
        })
    }

    async fn switch_to(&mut self, handle: AgentHandle) -> Result<()> {
        self.events = handle.subscribe();
        self.current = handle;
        self.pending_parts.clear();
        println!(
            "\n[switch] {}  session={}  kind={}  profile={}  status={}",
            self.current.id.chars().take(8).collect::<String>(),
            util::short_id(&self.current.session_id),
            self.current.kind,
            self.current.profile,
            self.current.status().label()
        );
        print_recent_history(self.registry.store.as_ref(), &self.current.session_id, 6).await?;
        Ok(())
    }
}

fn unquote(input: &str) -> &str {
    let input = input.trim();
    if (input.starts_with('"') && input.ends_with('"'))
        || (input.starts_with('\'') && input.ends_with('\''))
    {
        &input[1..input.len().saturating_sub(1)]
    } else {
        input
    }
}

#[derive(Default)]
struct RenderState {
    text_open: bool,
    printed_text: bool,
    reasoning_notified: bool,
}

fn render_event(
    event: &AgentEvent,
    json: bool,
    chat: bool,
    state: &mut RenderState,
) -> Option<(TurnFinishReason, Usage)> {
    if json {
        if let Ok(line) = serde_json::to_string(event) {
            println!("{line}");
        }
        if let AgentEventKind::TurnFinished { reason, usage } = &event.kind {
            return Some((*reason, usage.clone()));
        }
        return None;
    }

    match &event.kind {
        AgentEventKind::AssistantDelta { text } => {
            print!("{text}");
            let _ = std::io::stdout().flush();
            state.text_open = true;
            state.printed_text = true;
        }
        AgentEventKind::ReasoningDelta { .. } => {
            if chat && !state.reasoning_notified {
                state.reasoning_notified = true;
                println!("\n[thinking] …");
            }
        }
        AgentEventKind::AssistantMessage { text, usage, .. } => {
            if state.text_open {
                println!();
                state.text_open = false;
            }
            if !state.printed_text && !text.is_empty() {
                println!("{text}");
            }
            state.printed_text = false;
            if usage.reported && !chat {
                eprintln!("{}", format_usage(usage));
            }
        }
        AgentEventKind::UserMessage { .. } => {
            if state.text_open {
                println!();
                state.text_open = false;
            }
            state.printed_text = false;
            state.reasoning_notified = false;
        }
        AgentEventKind::ToolStarted {
            name, arguments, ..
        } => {
            if state.text_open {
                println!();
                state.text_open = false;
            }
            let args = util::one_line(&arguments.to_string(), 220);
            notice(chat, &format!("[tool] {name} {args}"));
        }
        AgentEventKind::ToolFinished {
            name,
            parts,
            is_error,
            duration_ms,
            ..
        } => {
            let preview = util::one_line(&parts_text(parts), 220);
            notice(
                chat,
                &format!(
                    "[tool] {name} {} {}ms  {}",
                    if *is_error { "failed" } else { "ok" },
                    duration_ms,
                    preview
                ),
            );
        }
        AgentEventKind::Queued { pending, .. } => {
            notice(chat, &format!("[queued] 已排队，待发送 {pending} 条"));
        }
        AgentEventKind::Usage { turn, session } => {
            if chat {
                println!(
                    "[usage] input {}  output {}  cached {}  hit {}",
                    turn.input_tokens,
                    turn.output_tokens,
                    turn.cached_tokens,
                    turn.cache_hit_rate()
                        .map(|rate| format!("{:.2}%", rate * 100.0))
                        .unwrap_or_else(|| "n/a".to_string())
                );
                if session.requests > 0 {
                    println!(
                        "[usage] 累计 {} 次请求，缓存命中率 {}",
                        session.requests,
                        session
                            .cache_hit_rate()
                            .map(|rate| format!("{:.2}%", rate * 100.0))
                            .unwrap_or_else(|| "n/a".to_string())
                    );
                }
            }
        }
        AgentEventKind::TurnFinished { reason, usage } => {
            if state.text_open {
                println!();
                state.text_open = false;
            }
            notice(chat, &format!("[turn] {}", reason_label(*reason)));
            if usage.reported {
                notice(chat, &format_usage(usage));
            }
            state.printed_text = false;
            state.reasoning_notified = false;
            return Some((*reason, usage.clone()));
        }
        AgentEventKind::Error { message } => {
            if state.text_open {
                println!();
                state.text_open = false;
            }
            notice(chat, &format!("[error] {message}"));
        }
        AgentEventKind::Note { text } => {
            notice(chat, &format!("[note] {text}"));
        }
        AgentEventKind::Status { status, detail } => {
            if matches!(status, AgentStatus::Stopping | AgentStatus::Error) {
                notice(
                    chat,
                    &format!(
                        "[status] {}{}",
                        status.label(),
                        detail
                            .as_ref()
                            .map(|d| format!(" · {d}"))
                            .unwrap_or_default()
                    ),
                );
            }
        }
    }
    None
}

fn notice(chat: bool, message: &str) {
    if chat {
        println!("{message}");
    } else {
        eprintln!("{message}");
    }
    let _ = std::io::stdout().flush();
}

fn format_usage(usage: &Usage) -> String {
    format!(
        "[tokens] input {}  output {}  cached {}  hit {}",
        usage.input_tokens,
        usage.output_tokens,
        usage.cached_tokens,
        usage
            .cache_hit_rate()
            .map(|rate| format!("{:.2}%", rate * 100.0))
            .unwrap_or_else(|| "n/a".to_string())
    )
}

fn reason_label(reason: TurnFinishReason) -> &'static str {
    match reason {
        TurnFinishReason::Completed => "completed",
        TurnFinishReason::Stopped => "stopped",
        TurnFinishReason::Error => "error",
        TurnFinishReason::Interrupted => "interrupted",
    }
}

async fn list_sessions(args: SessionsArgs, paths: &Paths) -> Result<()> {
    let store = SessionStore::open(&paths.db).await?;
    list_sessions_plain(store.as_ref(), args.limit).await
}

async fn list_sessions_plain(store: &SessionStore, limit: usize) -> Result<()> {
    let sessions = store.list_sessions(limit).await?;
    if sessions.is_empty() {
        println!("没有会话");
        return Ok(());
    }
    for session in sessions {
        println!(
            "{}  {}  {}  {}  {}  {}",
            util::short_id(&session.id),
            util::format_time(session.updated_at),
            session.status,
            session.profile,
            session
                .usage
                .cache_hit_rate()
                .map(|rate| format!("cache {:.1}%", rate * 100.0))
                .unwrap_or_else(|| "cache n/a".to_string()),
            session.title
        );
    }
    Ok(())
}

async fn inspect_session(args: InspectArgs, paths: &Paths) -> Result<()> {
    let store = SessionStore::open(&paths.db).await?;
    let session_id = match args.session {
        Some(session) => resolve_session_id(store.as_ref(), &session).await?,
        None => {
            store
                .list_sessions(1)
                .await?
                .into_iter()
                .next()
                .context("还没有任何会话")?
                .id
        }
    };
    let session = store
        .get_session(&session_id)
        .await?
        .with_context(|| format!("找不到会话: {session_id}"))?;
    let config = Config::load(&paths.config)?;
    let profile = config
        .model(&session.profile)
        .with_context(|| format!("模型配置 `{}` 不存在", session.profile))?;
    let report = context::inspection_report(store.as_ref(), profile, &session).await?;
    println!("{report}");
    Ok(())
}

async fn resolve_session_id(store: &SessionStore, input: &str) -> Result<String> {
    if store.get_session(input).await?.is_some() {
        return Ok(input.to_string());
    }
    let sessions = store.list_sessions(200).await?;
    let matches: Vec<SessionRecord> = sessions
        .into_iter()
        .filter(|session| session.id.starts_with(input))
        .collect();
    match matches.len() {
        0 => bail!("找不到会话: {input}"),
        1 => Ok(matches[0].id.clone()),
        _ => bail!(
            "会话 ID 前缀 `{input}` 匹配到多个会话: {}",
            matches
                .iter()
                .map(|session| util::short_id(&session.id))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

async fn print_recent_history(store: &SessionStore, session_id: &str, limit: usize) -> Result<()> {
    let events: Vec<StoredEvent> = store.load_events(session_id).await?;
    let mut rows = Vec::new();
    for event in &events {
        match event.kind.as_str() {
            "user_message" => {
                let parts: Vec<Part> =
                    serde_json::from_value(event.payload.get("parts").cloned().unwrap_or_default())
                        .unwrap_or_default();
                rows.push(format!("you> {}", util::one_line(&parts_text(&parts), 180)));
            }
            "assistant_message" => {
                let text = event
                    .payload
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if !text.trim().is_empty() {
                    rows.push(format!("seed> {}", util::one_line(text, 180)));
                }
            }
            _ => {}
        }
    }
    if rows.is_empty() {
        println!("(空会话)");
        return Ok(());
    }
    let start = rows.len().saturating_sub(limit);
    for row in &rows[start..] {
        println!("{row}");
    }
    Ok(())
}

fn print_help() {
    println!(
        r#"命令:
  /new [标题]        新建主 Agent 会话
  /sessions          列出会话
  /resume <id>       恢复会话
  /agents            列出运行中的 Agent
  /switch <id>       切换 Agent（不停止其他 Agent）
  /duplex [模型]     创建并切换到全双工助手，观察当前主 Agent
  /main              切回主 Agent
  /steer <文本>      立即引导（取消当前生成/工具）
  /stop              停止当前任务，保留待发送消息
  /image <路径>      添加图片附件（下一条消息）
  /file <路径>       添加文件引用（下一条消息）
  /paste             多行粘贴，单独一行 . 结束
  /inspect           查看系统提示词、有效上下文和 Token
  /model [名称]      查看或设置默认模型（只影响新会话）
  /status            当前 Agent 状态
  /help              显示帮助
  /quit              退出

运行中直接输入会排队，在当前响应和工具批次完成后发送。"#
    );
}

fn spawn_stdin_reader() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(line) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    rx
}

fn spawn_ctrl_c_listener() -> mpsc::UnboundedReceiver<()> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            if tokio::signal::ctrl_c().await.is_err() {
                break;
            }
            if tx.send(()).is_err() {
                break;
            }
        }
    });
    rx
}

fn print_prompt(handle: &AgentHandle) {
    print!("\nseed[{}]> ", handle.profile);
    let _ = std::io::stdout().flush();
}
