use crate::attachment::AttachmentStore;
use crate::config::{Config, ModelProfile};
use crate::context::{
    self, KIND_ASSISTANT_MESSAGE, KIND_ERROR, KIND_NOTE, KIND_TOOL_RESULT, KIND_TURN_FINISHED,
    KIND_USER_MESSAGE,
};
use crate::events::{AgentEvent, AgentEventKind, AgentStatus, TurnFinishReason};
use crate::model::{
    AssistantRecord, ModelDelta, ModelStream, Part, ToolCall, ToolOutcome, ToolResultRecord, Usage,
    UsageTotals, parts_text,
};
use crate::session::{NewSession, SessionRecord, SessionStore, StoredEvent};
use crate::tools::{self, ToolContext};
use crate::util::{self, now_unix};
use anyhow::{Context, Result, anyhow};
use serde_json::json;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub enum Command {
    Input { parts: Vec<Part> },
    Steer { parts: Vec<Part> },
    Stop,
    Shutdown,
}

#[derive(Clone)]
pub struct AgentHandle {
    pub id: String,
    pub session_id: String,
    pub profile: String,
    pub kind: String,
    commands: mpsc::Sender<Command>,
    events: broadcast::Sender<AgentEvent>,
    status: watch::Receiver<AgentStatus>,
}

impl AgentHandle {
    pub async fn send(&self, command: Command) -> Result<()> {
        self.commands
            .send(command)
            .await
            .map_err(|_| anyhow!("Agent 已停止，无法接收命令"))
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AgentEvent> {
        self.events.subscribe()
    }

    pub fn status(&self) -> AgentStatus {
        *self.status.borrow()
    }

    pub fn is_running(&self) -> bool {
        !matches!(self.status(), AgentStatus::Idle | AgentStatus::Error)
    }
}

pub struct SpawnOptions {
    pub cwd: PathBuf,
    pub profile: ModelProfile,
    pub session: Option<SessionRecord>,
    pub title: Option<String>,
    pub kind: String,
    pub observer_session: Option<String>,
    pub config: Arc<Config>,
    pub store: Arc<SessionStore>,
    pub attachments: Arc<AttachmentStore>,
}

pub struct Agent {
    id: String,
    session_id: String,
    title: String,
    profile: ModelProfile,
    duplex: bool,
    observer_session: Option<String>,
    system_prompt: String,
    cwd: PathBuf,
    store: Arc<SessionStore>,
    attachments: Arc<AttachmentStore>,
    config: Arc<Config>,
    client: crate::model::ModelClient,
    cmd_rx: mpsc::Receiver<Command>,
    events_tx: broadcast::Sender<AgentEvent>,
    status_tx: watch::Sender<AgentStatus>,
    event_id: u64,
    events: Vec<StoredEvent>,
    pending: VecDeque<Vec<Part>>,
    usage_totals: UsageTotals,
    semantic: Option<Arc<std::sync::Mutex<crate::semantic::SemanticGraph>>>,
    shutdown: CancellationToken,
    shutdown_requested: bool,
}

#[derive(Default)]
struct Control {
    steer: Vec<Vec<Part>>,
    stop: bool,
    shutdown: bool,
}

struct StreamOutcome {
    response: Option<AssistantRecord>,
    error: Option<anyhow::Error>,
    control: Control,
}

impl Agent {
    pub async fn spawn(options: SpawnOptions) -> Result<AgentHandle> {
        let SpawnOptions {
            cwd,
            profile,
            session,
            title,
            kind,
            observer_session,
            config,
            store,
            attachments,
        } = options;

        let cwd = util::absolute_path(
            &std::env::current_dir().unwrap_or_else(|_| cwd.clone()),
            &cwd,
        );
        let (session, events) = if let Some(session) = session {
            if session.protocol != profile.protocol.label() {
                return Err(anyhow!(
                    "会话协议 `{}` 与模型 `{}` 的协议 `{}` 不一致",
                    session.protocol,
                    profile.name,
                    profile.protocol.label()
                ));
            }
            if session.profile != profile.name {
                return Err(anyhow!(
                    "会话使用的模型配置是 `{}`，当前是 `{}`。请用原模型恢复会话",
                    session.profile,
                    profile.name
                ));
            }
            let events = store.load_events(&session.id).await?;
            let events = repair_incomplete_calls(&store, &session, events).await?;
            (session, events)
        } else {
            let session_id = Uuid::new_v4().to_string();
            let duplex = kind == "duplex";
            let system_prompt = context::build_system_prompt(&cwd, duplex);
            let title = title.unwrap_or_else(|| "新会话".to_string());
            let record = store
                .create_session(NewSession {
                    id: session_id.clone(),
                    title: title.clone(),
                    cwd: cwd.to_string_lossy().to_string(),
                    profile: profile.name.clone(),
                    protocol: profile.protocol.label().to_string(),
                    system_prompt: system_prompt.clone(),
                    kind: kind.clone(),
                    observer_session: observer_session.clone(),
                })
                .await?;
            (record, Vec::new())
        };

        let client = crate::model::ModelClient::new(
            profile.clone(),
            attachments.clone(),
            session.id.clone(),
            config.core.proxy.as_deref(),
        )?;

        let id = Uuid::new_v4().to_string();
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (events_tx, _) = broadcast::channel(1024);
        let (status_tx, status_rx) = watch::channel(AgentStatus::Idle);

        let handle = AgentHandle {
            id: id.clone(),
            session_id: session.id.clone(),
            profile: profile.name.clone(),
            kind: session.kind.clone(),
            commands: cmd_tx,
            events: events_tx.clone(),
            status: status_rx,
        };

        let duplex = session.kind == "duplex";
        let observer_session = session.observer_session.clone();
        let usage_totals = session.usage.clone();
        let system_prompt = session.system_prompt.clone();
        let title = session.title.clone();
        let session_id = session.id.clone();
        let semantic_log = std::env::var("SEED_SEMANTIC_LOG")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from);
        let semantic = if config.core.semantic_graph
            && std::env::var("SEED_DISABLE_SEMANTIC").ok().as_deref() != Some("1")
        {
            Some(Arc::new(std::sync::Mutex::new(
                crate::semantic::SemanticGraph::new(cwd.clone(), semantic_log),
            )))
        } else {
            None
        };

        let agent = Agent {
            id,
            session_id,
            title,
            profile,
            duplex,
            observer_session,
            system_prompt,
            cwd,
            store,
            attachments,
            config,
            client,
            cmd_rx,
            events_tx,
            status_tx,
            event_id: 0,
            events,
            pending: VecDeque::new(),
            usage_totals,
            semantic,
            shutdown: CancellationToken::new(),
            shutdown_requested: false,
        };
        tokio::spawn(async move {
            agent.run().await;
        });
        Ok(handle)
    }

    async fn run(mut self) {
        if let Err(error) = self.set_status(AgentStatus::Idle, None).await {
            tracing::warn!("设置初始状态失败: {error:#}");
        }
        loop {
            if self.shutdown.is_cancelled() {
                break;
            }
            let command = self.cmd_rx.recv().await;
            match command {
                Some(Command::Input { parts }) | Some(Command::Steer { parts }) => {
                    if !parts.is_empty() {
                        self.pending.push_back(parts);
                    }
                    if let Err(error) = self.run_turn().await
                        && let Err(report_error) =
                            self.fail_turn(&format!("Agent 循环失败: {error:#}")).await
                    {
                        tracing::error!("记录 Agent 错误失败: {report_error:#}");
                        break;
                    }
                }
                Some(Command::Stop) => {
                    self.emit(AgentEventKind::Note {
                        text: "当前没有运行中的任务。".to_string(),
                    });
                }
                Some(Command::Shutdown) | None => {
                    self.shutdown.cancel();
                    break;
                }
            }
            if self.shutdown_requested {
                break;
            }
        }
    }

    async fn run_turn(&mut self) -> Result<()> {
        loop {
            while let Some(parts) = self.pending.pop_front() {
                self.append_user(parts).await?;
            }
            if self.shutdown.is_cancelled() {
                self.finish_turn(TurnFinishReason::Stopped, Usage::default())
                    .await?;
                return Ok(());
            }

            let ctx = self.build_context()?;
            let estimate = context::estimate_context(&ctx);
            let reserved_output = self.profile.max_output_tokens.unwrap_or(0);
            let usable_window = self
                .profile
                .context_window
                .saturating_sub(reserved_output)
                .max(1);
            if estimate.total_tokens > usable_window {
                let message = format!(
                    "上下文估算约 {} tokens，超过可用窗口 {}（模型窗口 {}，为输出预留 {}）。Seed 没有自动压缩；请新建会话或缩小输入。估算不是服务端实报。",
                    estimate.total_tokens,
                    usable_window,
                    self.profile.context_window,
                    reserved_output
                );
                self.record_error(&message).await?;
                self.finish_turn(TurnFinishReason::Error, Usage::default())
                    .await?;
                return Ok(());
            }
            if estimate.total_tokens * 10 >= usable_window * 9 {
                self.emit(AgentEventKind::Note {
                    text: format!(
                        "上下文估算约 {} tokens，已接近可用窗口 {}。",
                        estimate.total_tokens, usable_window
                    ),
                });
            }

            let phase = self.shutdown.child_token();
            self.set_status(AgentStatus::Thinking, Some("等待模型响应".to_string()))
                .await?;
            let stream = match self.client.open(&ctx, phase.clone()).await {
                Ok(stream) => stream,
                Err(error) => {
                    self.record_error(&format!("{error:#}")).await?;
                    self.finish_turn(TurnFinishReason::Error, Usage::default())
                        .await?;
                    return Ok(());
                }
            };

            let outcome = self.consume_stream(stream, &phase).await?;
            if self.shutdown_requested {
                self.finish_turn(TurnFinishReason::Stopped, Usage::default())
                    .await?;
                return Ok(());
            }

            let Some(record) = outcome.response else {
                if !outcome.control.steer.is_empty() {
                    if let Some(error) = &outcome.error {
                        self.emit(AgentEventKind::Note {
                            text: format!("模型请求在引导时结束: {error:#}"),
                        });
                    }
                    self.append_steer_messages(outcome.control.steer).await?;
                    continue;
                }
                if outcome.control.stop {
                    self.finish_turn(TurnFinishReason::Stopped, Usage::default())
                        .await?;
                    return Ok(());
                }
                let message = outcome
                    .error
                    .map(|error| format!("{error:#}"))
                    .unwrap_or_else(|| "模型请求没有返回结果".to_string());
                self.record_error(&message).await?;
                self.finish_turn(TurnFinishReason::Error, Usage::default())
                    .await?;
                return Ok(());
            };

            let mut control = outcome.control;
            let usage = record.usage.clone();
            self.persist_assistant(&record).await?;
            self.observe_semantic_response(&record);

            let after = self.drain_commands(&phase).await?;
            merge_control(&mut control, after);
            if control.shutdown {
                self.shutdown_requested = true;
                self.shutdown.cancel();
            }
            if control.shutdown || control.stop {
                self.cancel_all_calls(&record.tool_calls, "任务已停止；该工具调用没有执行。")
                    .await?;
                self.finish_turn(TurnFinishReason::Stopped, usage).await?;
                return Ok(());
            }
            if !control.steer.is_empty() {
                self.cancel_all_calls(
                    &record.tool_calls,
                    "用户立即引导；该工具调用没有执行，不要假设它已经生效。",
                )
                .await?;
                self.append_steer_messages(control.steer).await?;
                continue;
            }

            if record.tool_calls.is_empty() {
                if self.pending.is_empty() {
                    self.finish_turn(TurnFinishReason::Completed, usage).await?;
                    return Ok(());
                }
                continue;
            }

            let tools_control = self
                .execute_tools(&record.tool_calls, phase.clone())
                .await?;
            if tools_control.shutdown {
                self.shutdown_requested = true;
                self.shutdown.cancel();
            }
            if tools_control.shutdown || tools_control.stop {
                self.finish_turn(TurnFinishReason::Stopped, usage).await?;
                return Ok(());
            }
            if !tools_control.steer.is_empty() {
                self.append_steer_messages(tools_control.steer).await?;
            }
            continue;
        }
    }

    async fn consume_stream(
        &mut self,
        stream: ModelStream,
        phase: &CancellationToken,
    ) -> Result<StreamOutcome> {
        let ModelStream {
            mut deltas,
            mut completion,
        } = stream;
        let mut response = None;
        let mut error = None;
        let mut control = Control::default();
        let mut streaming_started = false;

        loop {
            tokio::select! {
                biased;
                result = &mut completion => {
                    match result {
                        Ok(Ok(record)) => response = Some(record),
                        Ok(Err(err)) => error = Some(err),
                        Err(err) => error = Some(anyhow!("模型流任务异常结束: {err}")),
                    }
                    break;
                }
                command = self.cmd_rx.recv() => {
                    match command {
                        Some(command) => self.apply_command(command, phase, &mut control).await?,
                        None => {
                            control.shutdown = true;
                            control.stop = true;
                            self.shutdown.cancel();
                            phase.cancel();
                        }
                    }
                }
                delta = deltas.recv() => {
                    if !control.steer.is_empty() || control.stop || control.shutdown {
                        continue;
                    }
                    match delta {
                        Some(ModelDelta::Text(text)) => {
                            if !streaming_started {
                                streaming_started = true;
                                self.set_status(AgentStatus::Streaming, None).await?;
                            }
                            self.emit(AgentEventKind::AssistantDelta { text });
                        }
                        Some(ModelDelta::Reasoning(text)) => {
                            if !streaming_started {
                                streaming_started = true;
                                self.set_status(AgentStatus::Streaming, None).await?;
                            }
                            self.emit(AgentEventKind::ReasoningDelta { text });
                        }
                        None => {}
                    }
                }
            }
        }

        Ok(StreamOutcome {
            response,
            error,
            control,
        })
    }

    async fn execute_tools(
        &mut self,
        calls: &[ToolCall],
        phase: CancellationToken,
    ) -> Result<Control> {
        self.set_status(
            AgentStatus::WaitingTools,
            Some(format!("执行 {} 个工具调用", calls.len())),
        )
        .await?;
        for (index, call) in calls.iter().enumerate() {
            self.emit(AgentEventKind::ToolStarted {
                index,
                call_id: call.id.clone(),
                name: call.name.clone(),
                arguments: call.arguments.clone(),
            });
        }

        let ctx = self.tool_context(phase.clone());
        let (tx, mut rx) = mpsc::channel(64);
        let calls_vec = calls.to_vec();
        let max_concurrency = self.config.core.max_concurrency;
        let task = tokio::spawn(tools::scheduler::run(
            calls_vec,
            ctx,
            max_concurrency,
            tx,
            tools::execute,
        ));
        let mut completed = vec![false; calls.len()];
        let mut control = Control::default();

        loop {
            tokio::select! {
                biased;
                progress = rx.recv() => {
                    match progress {
                        Some((index, outcome)) => {
                            if index < calls.len() && !completed[index] {
                                self.persist_tool_result(index, &calls[index], outcome).await?;
                                completed[index] = true;
                            }
                        }
                        None => break,
                    }
                }
                command = self.cmd_rx.recv() => {
                    match command {
                        Some(command) => self.apply_command(command, &phase, &mut control).await?,
                        None => {
                            control.shutdown = true;
                            control.stop = true;
                            self.shutdown.cancel();
                            phase.cancel();
                        }
                    }
                }
            }
        }

        if let Err(error) = task.await {
            self.emit(AgentEventKind::Note {
                text: format!("工具调度任务异常结束: {error}"),
            });
        }

        for (index, call) in calls.iter().enumerate() {
            if !completed[index] {
                let outcome =
                    ToolOutcome::error("工具任务在记录结果前异常结束。不要假设该操作已经成功。");
                self.persist_tool_result(index, call, outcome).await?;
                completed[index] = true;
            }
        }

        let after = self.drain_commands(&phase).await?;
        merge_control(&mut control, after);
        if control.shutdown {
            self.shutdown_requested = true;
            self.shutdown.cancel();
        }
        Ok(control)
    }

    fn tool_context(&self, cancel: CancellationToken) -> ToolContext {
        ToolContext {
            cwd: self.cwd.clone(),
            session_id: self.session_id.clone(),
            attachments: self.attachments.clone(),
            store: self.store.clone(),
            observer_session: if self.duplex {
                self.observer_session.clone()
            } else {
                None
            },
            supports_images: self.profile.supports_images,
            shell_timeout: Duration::from_millis(self.config.core.shell_timeout_ms),
            max_read_lines: self.config.core.max_read_lines,
            output_bytes: self.config.core.tool_output_bytes,
            cancel,
            semantic: self.semantic.clone(),
        }
    }

    fn build_context(&self) -> Result<crate::model::RequestContext> {
        let mut ctx = context::build_request_context(
            &self.profile,
            self.duplex,
            &self.system_prompt,
            &self.events,
        )?;
        if let Some(semantic) = &self.semantic {
            ctx.tools.push(crate::tools::graph::definition());
            let block = {
                let mut graph = semantic
                    .lock()
                    .map_err(|_| anyhow!("语义图谱锁已损坏"))?;
                graph.set_root(&self.root_prompt());
                // Plan before scheduling: unaddressed focus items gain score.
                graph.build_injection()
            };
            if let Some(block) = block {
                // System role keeps the synthetic context from masquerading as
                // a user instruction (and from being persisted as one).
                ctx.system.push_str("\n\n");
                ctx.system.push_str(&block);
            }
        }
        Ok(ctx)
    }

    fn root_prompt(&self) -> String {
        self.events
            .iter()
            .find(|event| event.kind == KIND_USER_MESSAGE)
            .and_then(|event| {
                serde_json::from_value::<Vec<Part>>(event.payload.get("parts")?.clone()).ok()
            })
            .map(|parts| parts_text(&parts))
            .unwrap_or_default()
    }

    async fn apply_command(
        &mut self,
        command: Command,
        phase: &CancellationToken,
        control: &mut Control,
    ) -> Result<()> {
        match command {
            Command::Input { parts } => {
                if !parts.is_empty() {
                    self.pending.push_back(parts.clone());
                    self.emit(AgentEventKind::Queued {
                        parts,
                        pending: self.pending.len(),
                    });
                }
            }
            Command::Steer { parts } => {
                if !parts.is_empty() {
                    control.steer.push(parts);
                    self.set_status(AgentStatus::Stopping, Some("立即引导".to_string()))
                        .await?;
                    self.emit(AgentEventKind::Note {
                        text: "立即引导：取消当前生成或工具阶段，随后追加用户消息。".to_string(),
                    });
                    phase.cancel();
                }
            }
            Command::Stop => {
                control.stop = true;
                self.set_status(AgentStatus::Stopping, Some("用户停止".to_string()))
                    .await?;
                phase.cancel();
            }
            Command::Shutdown => {
                control.shutdown = true;
                control.stop = true;
                self.shutdown_requested = true;
                self.shutdown.cancel();
                phase.cancel();
            }
        }
        Ok(())
    }

    async fn drain_commands(&mut self, phase: &CancellationToken) -> Result<Control> {
        let mut control = Control::default();
        while let Ok(command) = self.cmd_rx.try_recv() {
            self.apply_command(command, phase, &mut control).await?;
        }
        Ok(control)
    }

    fn observe_semantic_response(&mut self, record: &AssistantRecord) {
        let Some(semantic) = &self.semantic else {
            return;
        };
        let arguments = record
            .tool_calls
            .iter()
            .map(|call| call.arguments_description())
            .collect::<Vec<_>>()
            .join("\n");
        if let Ok(mut graph) = semantic.lock() {
            graph.note_response(&record.text, &arguments);
        }
    }

    async fn append_user(&mut self, parts: Vec<Part>) -> Result<()> {
        if parts.is_empty() {
            return Ok(());
        }
        let first_user = !self
            .events
            .iter()
            .any(|event| event.kind == KIND_USER_MESSAGE);
        let payload = json!({ "parts": parts });
        self.persist(KIND_USER_MESSAGE, &payload).await?;
        self.emit(AgentEventKind::UserMessage {
            parts,
            queued: false,
            pending: self.pending.len(),
        });
        if first_user && self.title == "新会话" {
            let text = payload
                .get("parts")
                .and_then(|value| serde_json::from_value::<Vec<Part>>(value.clone()).ok())
                .map(|parts| parts_text(&parts))
                .unwrap_or_default();
            let title = util::one_line(&text, 40);
            if !title.trim().is_empty() {
                self.title = title.clone();
                self.store.set_title(&self.session_id, &title).await?;
            }
        }
        Ok(())
    }

    async fn append_steer_messages(&mut self, messages: Vec<Vec<Part>>) -> Result<()> {
        for parts in messages {
            self.append_user(parts).await?;
        }
        Ok(())
    }

    async fn persist_assistant(&mut self, record: &AssistantRecord) -> Result<()> {
        let payload = serde_json::to_value(record).context("序列化助手消息失败")?;
        self.persist(KIND_ASSISTANT_MESSAGE, &payload).await?;
        self.emit(AgentEventKind::AssistantMessage {
            text: record.text.clone(),
            reasoning: record.reasoning.clone(),
            tool_calls: record.tool_calls.clone(),
            usage: record.usage.clone(),
        });
        let totals = self
            .store
            .add_usage(&self.session_id, &record.usage)
            .await?;
        self.usage_totals = totals.clone();
        if record.usage.reported {
            self.emit(AgentEventKind::Usage {
                turn: record.usage.clone(),
                session: totals,
            });
        }
        Ok(())
    }

    async fn persist_tool_result(
        &mut self,
        index: usize,
        call: &ToolCall,
        outcome: ToolOutcome,
    ) -> Result<()> {
        let record = ToolResultRecord {
            call_id: call.id.clone(),
            name: call.name.clone(),
            parts: outcome.parts.clone(),
            is_error: outcome.is_error,
            duration_ms: outcome.duration_ms,
        };
        let payload = serde_json::to_value(&record).context("序列化工具结果失败")?;
        self.persist(KIND_TOOL_RESULT, &payload).await?;
        if let Some(semantic) = &self.semantic {
            let output = parts_text(&record.parts);
            if let Ok(mut graph) = semantic.lock() {
                graph.record_tool_result(
                    &record.call_id,
                    &record.name,
                    &call.arguments,
                    record.is_error,
                    &output,
                );
            }
        }
        self.emit(AgentEventKind::ToolFinished {
            index,
            call_id: call.id.clone(),
            name: call.name.clone(),
            parts: outcome.parts,
            is_error: outcome.is_error,
            duration_ms: outcome.duration_ms,
        });
        Ok(())
    }

    async fn cancel_all_calls(&mut self, calls: &[ToolCall], reason: &str) -> Result<()> {
        for (index, call) in calls.iter().enumerate() {
            let outcome = ToolOutcome::error(reason.to_string());
            self.persist_tool_result(index, call, outcome).await?;
        }
        Ok(())
    }

    async fn record_error(&mut self, message: &str) -> Result<()> {
        let payload = json!({ "message": message });
        self.persist(KIND_ERROR, &payload).await?;
        self.emit(AgentEventKind::Error {
            message: message.to_string(),
        });
        Ok(())
    }

    async fn fail_turn(&mut self, message: &str) -> Result<()> {
        self.record_error(message).await?;
        self.finish_turn(TurnFinishReason::Error, Usage::default())
            .await
    }

    async fn finish_turn(&mut self, reason: TurnFinishReason, usage: Usage) -> Result<()> {
        let payload = json!({ "reason": reason, "usage": usage });
        self.persist(KIND_TURN_FINISHED, &payload).await?;
        self.emit(AgentEventKind::TurnFinished { reason, usage });
        let status = if reason == TurnFinishReason::Error {
            AgentStatus::Error
        } else {
            AgentStatus::Idle
        };
        let detail = if reason == TurnFinishReason::Stopped && !self.pending.is_empty() {
            Some(format!("已停止；待发送 {} 条消息", self.pending.len()))
        } else {
            None
        };
        self.set_status(status, detail).await?;
        if reason == TurnFinishReason::Stopped && !self.pending.is_empty() {
            self.emit(AgentEventKind::Note {
                text: format!(
                    "任务已停止，待发送队列中保留 {} 条消息，不会静默丢弃。",
                    self.pending.len()
                ),
            });
        }
        Ok(())
    }

    async fn set_status(&mut self, status: AgentStatus, detail: Option<String>) -> Result<()> {
        self.emit(AgentEventKind::Status { status, detail });
        let _ = self.status_tx.send(status);
        self.store
            .set_status(&self.session_id, status.label())
            .await?;
        Ok(())
    }

    async fn persist(&mut self, kind: &str, payload: &serde_json::Value) -> Result<i64> {
        let seq = self
            .store
            .append_event(&self.session_id, kind, payload)
            .await?;
        self.events.push(StoredEvent {
            seq,
            kind: kind.to_string(),
            payload: payload.clone(),
            at: now_unix(),
        });
        Ok(seq)
    }

    fn emit(&mut self, kind: AgentEventKind) {
        self.event_id += 1;
        let event = AgentEvent {
            id: self.event_id,
            agent_id: self.id.clone(),
            session_id: self.session_id.clone(),
            at: now_unix(),
            kind,
        };
        let _ = self.events_tx.send(event);
    }
}

fn merge_control(target: &mut Control, source: Control) {
    target.steer.extend(source.steer);
    target.stop |= source.stop;
    target.shutdown |= source.shutdown;
}

async fn repair_incomplete_calls(
    store: &SessionStore,
    session: &SessionRecord,
    mut events: Vec<StoredEvent>,
) -> Result<Vec<StoredEvent>> {
    let Some(last_assistant) = events
        .iter()
        .rposition(|event| event.kind == KIND_ASSISTANT_MESSAGE)
    else {
        return Ok(events);
    };
    if events[last_assistant + 1..]
        .iter()
        .any(|event| event.kind == KIND_USER_MESSAGE || event.kind == KIND_ASSISTANT_MESSAGE)
    {
        return Ok(events);
    }
    let record: AssistantRecord =
        match serde_json::from_value(events[last_assistant].payload.clone()) {
            Ok(record) => record,
            Err(_) => return Ok(events),
        };
    if record.tool_calls.is_empty() {
        return Ok(events);
    }
    let mut seen = std::collections::BTreeSet::new();
    for event in &events[last_assistant + 1..] {
        if event.kind == KIND_TOOL_RESULT
            && let Some(call_id) = event.payload.get("call_id").and_then(|v| v.as_str())
        {
            seen.insert(call_id.to_string());
        }
    }
    let missing: Vec<ToolCall> = record
        .tool_calls
        .iter()
        .filter(|call| !seen.contains(&call.id))
        .cloned()
        .collect();
    if missing.is_empty() {
        return Ok(events);
    }
    for call in &missing {
        let result = ToolResultRecord::interrupted(
            call,
            "会话恢复时发现这次工具调用没有记录结果。Seed 没有自动重试它；不要假设该操作已经成功。",
        );
        let payload = serde_json::to_value(&result)?;
        let seq = store
            .append_event(&session.id, KIND_TOOL_RESULT, &payload)
            .await?;
        events.push(StoredEvent {
            seq,
            kind: KIND_TOOL_RESULT.to_string(),
            payload,
            at: now_unix(),
        });
    }
    let note = json!({
        "text": format!(
            "恢复会话：{} 个未完成的工具调用已补记为中断，未自动重试。",
            missing.len()
        )
    });
    let seq = store.append_event(&session.id, KIND_NOTE, &note).await?;
    events.push(StoredEvent {
        seq,
        kind: KIND_NOTE.to_string(),
        payload: note,
        at: now_unix(),
    });
    Ok(events)
}
