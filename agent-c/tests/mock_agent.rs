use seed::agent::{Agent, AgentHandle, Command, SpawnOptions};
use seed::attachment::AttachmentStore;
use seed::config::{Config, Protocol};
use seed::events::{AgentEvent, AgentEventKind, TurnFinishReason};
use seed::model::{AssistantRecord, Part, ToolCall, ToolResultRecord, Usage, parts_text};
use seed::session::{NewSession, SessionStore};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

struct RecordedRequest {
    path: String,
    body: String,
}

struct Script {
    status: u16,
    chunks: Vec<(u64, String)>,
}

struct MockServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    scripts: Arc<Mutex<VecDeque<Script>>>,
    task: JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockServer {
    async fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let scripts = Arc::new(Mutex::new(VecDeque::<Script>::new()));
        let requests_for_task = requests.clone();
        let scripts_for_task = scripts.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let requests = requests_for_task.clone();
                let scripts = scripts_for_task.clone();
                tokio::spawn(async move {
                    let Some(request) = read_request(&mut socket).await else {
                        return;
                    };
                    requests.lock().unwrap().push(request);
                    let script = scripts.lock().unwrap().pop_front();
                    match script {
                        Some(script) => {
                            let head = format!(
                                "HTTP/1.1 {} {}\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
                                script.status,
                                if script.status == 200 { "OK" } else { "Error" }
                            );
                            if socket.write_all(head.as_bytes()).await.is_err() {
                                return;
                            }
                            for (delay_ms, chunk) in script.chunks {
                                if delay_ms > 0 {
                                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                                }
                                if socket.write_all(chunk.as_bytes()).await.is_err() {
                                    return;
                                }
                                if socket.flush().await.is_err() {
                                    return;
                                }
                            }
                            let _ = socket.shutdown().await;
                        }
                        None => {
                            let body = "no scripted response";
                            let head = format!(
                                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = socket.write_all(head.as_bytes()).await;
                            let _ = socket.write_all(body.as_bytes()).await;
                            let _ = socket.shutdown().await;
                        }
                    }
                });
            }
        });
        Self {
            addr,
            requests,
            scripts,
            task,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    fn push(&self, chunks: Vec<(u64, String)>) {
        self.scripts.lock().unwrap().push_back(Script {
            status: 200,
            chunks,
        });
    }

    fn requests(&self) -> Vec<(String, String)> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| (request.path.clone(), request.body.clone()))
            .collect()
    }
}

async fn read_request(socket: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buffer = Vec::new();
    let mut temp = [0u8; 8192];
    let header_end = loop {
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            break position;
        }
        let read = socket.read(&mut temp).await.ok()?;
        if read == 0 || buffer.len() > 4 * 1024 * 1024 {
            return None;
        }
        buffer.extend_from_slice(&temp[..read]);
    };
    let header = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = header.split("\r\n");
    let request_line = lines.next()?;
    let path = request_line.split_whitespace().nth(1)?.to_string();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().ok()?;
        }
    }
    let body_start = header_end + 4;
    while buffer.len() < body_start + content_length {
        let read = socket.read(&mut temp).await.ok()?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&temp[..read]);
    }
    let body =
        String::from_utf8_lossy(&buffer[body_start..body_start + content_length]).to_string();
    Some(RecordedRequest { path, body })
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn sse(value: Value) -> String {
    format!("data: {}\n\n", serde_json::to_string(&value).unwrap())
}

fn chat_text(text: &str) -> String {
    sse(json!({
        "id": "chatcmpl",
        "choices": [{
            "index": 0,
            "delta": { "role": "assistant", "content": text },
            "finish_reason": null
        }]
    }))
}

fn chat_tool_call(id: &str, name: &str, arguments: &str) -> String {
    sse(json!({
        "id": "chatcmpl",
        "choices": [{
            "index": 0,
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": arguments
                    }
                }]
            },
            "finish_reason": null
        }]
    }))
}

fn chat_finish(reason: &str, usage: Value) -> String {
    sse(json!({
        "id": "chatcmpl",
        "choices": [{
            "index": 0,
            "delta": {},
            "finish_reason": reason
        }],
        "usage": usage
    }))
}

fn done() -> String {
    "data: [DONE]\n\n".to_string()
}

struct TestEnv {
    _dir: tempfile::TempDir,
    cwd: PathBuf,
    store: Arc<SessionStore>,
    attachments: Arc<AttachmentStore>,
    config: Arc<Config>,
}

async fn setup(server: &MockServer, protocol: &str, files: &[(&str, &str)]) -> TestEnv {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_path_buf();
    for (name, content) in files {
        let path = cwd.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }
    let toml = format!(
        r#"
[core]
max_concurrency = 4
shell_timeout_ms = 5000
tool_output_bytes = 65536
max_read_lines = 200
log = "warn"

[defaults]
model = "mock"

[[models]]
name = "mock"
protocol = "{protocol}"
base_url = "{}"
model = "mock-1"
api_key = "sk-test-secret"
context_window = 100000
max_output_tokens = 128
supports_images = true
"#,
        server.base_url()
    );
    let config = Arc::new(Config::from_toml_str(&toml).unwrap());
    let store = SessionStore::open(&cwd.join("seed.db")).await.unwrap();
    let attachments = Arc::new(AttachmentStore::new(cwd.join("attachments")).unwrap());
    TestEnv {
        _dir: dir,
        cwd,
        store,
        attachments,
        config,
    }
}

async fn spawn(env: &TestEnv, kind: &str, observer: Option<String>) -> AgentHandle {
    let profile = env.config.default_model().unwrap().clone();
    Agent::spawn(SpawnOptions {
        cwd: env.cwd.clone(),
        profile,
        session: None,
        title: None,
        kind: kind.to_string(),
        observer_session: observer,
        config: env.config.clone(),
        store: env.store.clone(),
        attachments: env.attachments.clone(),
    })
    .await
    .unwrap()
}

async fn collect_turn(
    receiver: &mut broadcast::Receiver<AgentEvent>,
    seconds: u64,
) -> (Vec<AgentEvent>, TurnFinishReason) {
    tokio::time::timeout(Duration::from_secs(seconds), async {
        let mut events = Vec::new();
        let reason = loop {
            match receiver.recv().await {
                Ok(event) => {
                    let finished = match &event.kind {
                        AgentEventKind::TurnFinished { reason, .. } => Some(*reason),
                        _ => None,
                    };
                    events.push(event);
                    if let Some(reason) = finished {
                        break reason;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("event channel closed before turn finished")
                }
            }
        };
        (events, reason)
    })
    .await
    .expect("turn timed out")
}

#[tokio::test]
async fn chat_completions_loop_keeps_prefix_byte_stable() {
    let server = MockServer::start().await;
    server.push(vec![
        (0, chat_text("Reading.")),
        (
            0,
            sse(json!({
                "id": "chatcmpl",
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_1",
                            "type": "function",
                            "function": {
                                "name": "Read",
                                "arguments": "{\"path\":\"note.txt\"}"
                            }
                        }]
                    },
                    "finish_reason": null
                }]
            })),
        ),
        (
            0,
            chat_finish(
                "tool_calls",
                json!({
                    "prompt_tokens": 100,
                    "completion_tokens": 10,
                    "total_tokens": 110,
                    "prompt_tokens_details": { "cached_tokens": 80 }
                }),
            ),
        ),
        (0, done()),
    ]);
    server.push(vec![
        (0, chat_text("Done.")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 140,
                    "completion_tokens": 5,
                    "total_tokens": 145,
                    "prompt_tokens_details": { "cached_tokens": 120 }
                }),
            ),
        ),
        (0, done()),
    ]);

    let env = setup(&server, "openai_chat", &[("note.txt", "hello\n")]).await;
    let handle = spawn(&env, "main", None).await;
    let mut events = handle.subscribe();
    handle
        .send(Command::Input {
            parts: vec![Part::text("read note.txt")],
        })
        .await
        .unwrap();
    let (events, reason) = collect_turn(&mut events, 10).await;
    assert_eq!(reason, TurnFinishReason::Completed);

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].0, "/v1/chat/completions");
    let first: Value = serde_json::from_str(&requests[0].1).unwrap();
    let second: Value = serde_json::from_str(&requests[1].1).unwrap();

    assert_eq!(first["tools"], second["tools"]);
    let first_tools = first["tools"].as_array().unwrap();
    let tool_names: Vec<&str> = first_tools
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tool_names,
        ["Read", "Write", "Edit", "Grep", "Glob", "Shell"]
    );

    let first_messages = first["messages"].as_array().unwrap();
    let second_messages = second["messages"].as_array().unwrap();
    assert!(second_messages.len() > first_messages.len());
    let stable_prefix = Value::Array(second_messages[..first_messages.len()].to_vec());
    assert_eq!(
        serde_json::to_string(&Value::Array(first_messages.clone())).unwrap(),
        serde_json::to_string(&stable_prefix).unwrap()
    );
    assert_eq!(
        first["messages"][0]["content"],
        second["messages"][0]["content"]
    );
    assert!(
        first["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Seed")
    );
    assert!(!requests[0].1.contains("sk-test-secret"));

    let last = second_messages.last().unwrap();
    assert_eq!(last["role"], "tool");
    assert_eq!(last["tool_call_id"], "call_1");
    assert!(last["content"].as_str().unwrap().contains("hello"));

    assert!(events.iter().any(|event| matches!(
        &event.kind,
        AgentEventKind::ToolFinished { name, is_error: false, .. } if name == "Read"
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        AgentEventKind::AssistantMessage { text, .. } if text == "Done."
    )));
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        AgentEventKind::Usage { turn, .. } if turn.cached_tokens == 120
    )));

    let stored = env.store.load_events(&handle.session_id).await.unwrap();
    let kinds: Vec<&str> = stored.iter().map(|event| event.kind.as_str()).collect();
    assert!(kinds.contains(&"user_message"));
    assert!(kinds.contains(&"assistant_message"));
    assert!(kinds.contains(&"tool_result"));
    assert!(kinds.contains(&"turn_finished"));
}

#[tokio::test]
async fn queued_message_is_appended_before_next_request() {
    let server = MockServer::start().await;
    server.push(vec![
        (0, chat_text("first")),
        (
            800,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 50,
                    "completion_tokens": 2,
                    "total_tokens": 52
                }),
            ),
        ),
        (0, done()),
    ]);
    server.push(vec![
        (0, chat_text("second")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 60,
                    "completion_tokens": 2,
                    "total_tokens": 62
                }),
            ),
        ),
        (0, done()),
    ]);

    let env = setup(&server, "openai_chat", &[]).await;
    let handle = spawn(&env, "main", None).await;
    let mut events = handle.subscribe();
    handle
        .send(Command::Input {
            parts: vec![Part::text("first task")],
        })
        .await
        .unwrap();
    loop {
        match events.recv().await.unwrap().kind {
            AgentEventKind::AssistantDelta { text } if text == "first" => break,
            _ => continue,
        }
    }
    handle
        .send(Command::Input {
            parts: vec![Part::text("queued message")],
        })
        .await
        .unwrap();
    let (events, reason) = collect_turn(&mut events, 10).await;
    assert_eq!(reason, TurnFinishReason::Completed);
    assert!(
        events
            .iter()
            .any(|event| matches!(&event.kind, AgentEventKind::Queued { .. }))
    );

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let second: Value = serde_json::from_str(&requests[1].1).unwrap();
    let messages = second["messages"].as_array().unwrap();
    let last_user = messages
        .iter()
        .rev()
        .find(|message| message["role"] == "user")
        .unwrap();
    assert_eq!(last_user["content"], "queued message");
}

#[tokio::test]
async fn immediate_steer_cancels_stream_and_sends_new_request() {
    let server = MockServer::start().await;
    server.push(vec![
        (0, chat_text("working")),
        (
            7000,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 20,
                    "completion_tokens": 1,
                    "total_tokens": 21
                }),
            ),
        ),
        (0, done()),
    ]);
    server.push(vec![
        (0, chat_text("steered")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 30,
                    "completion_tokens": 1,
                    "total_tokens": 31
                }),
            ),
        ),
        (0, done()),
    ]);

    let env = setup(&server, "openai_chat", &[]).await;
    let handle = spawn(&env, "main", None).await;
    let mut events = handle.subscribe();
    handle
        .send(Command::Input {
            parts: vec![Part::text("old task")],
        })
        .await
        .unwrap();
    loop {
        match events.recv().await.unwrap().kind {
            AgentEventKind::AssistantDelta { text } if text == "working" => break,
            _ => continue,
        }
    }
    handle
        .send(Command::Steer {
            parts: vec![Part::text("new plan")],
        })
        .await
        .unwrap();
    let (events, reason) = collect_turn(&mut events, 10).await;
    assert_eq!(reason, TurnFinishReason::Completed);
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        AgentEventKind::Note { text } if text.contains("立即引导")
    )));

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let second: Value = serde_json::from_str(&requests[1].1).unwrap();
    let messages = second["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    assert_eq!(last["role"], "user");
    assert_eq!(last["content"], "new plan");
    let assistant_count = messages
        .iter()
        .filter(|message| message["role"] == "assistant")
        .count();
    assert_eq!(assistant_count, 0, "partial stream must not be persisted");
}

#[tokio::test]
async fn responses_loop_replays_native_output_items() {
    let server = MockServer::start().await;
    let first_message = json!({
        "type": "message",
        "id": "msg_1",
        "status": "completed",
        "role": "assistant",
        "content": [{ "type": "output_text", "text": "Reading.", "annotations": [] }]
    });
    let function_call = json!({
        "type": "function_call",
        "id": "fc_1",
        "call_id": "call_1",
        "name": "Read",
        "arguments": "{\"path\":\"note.txt\"}",
        "status": "completed"
    });
    let first_completed = json!({
        "type": "response.completed",
        "response": {
            "id": "resp_1",
            "status": "completed",
            "output": [first_message, function_call],
            "usage": {
                "input_tokens": 100,
                "output_tokens": 10,
                "total_tokens": 110,
                "input_tokens_details": { "cached_tokens": 80 }
            }
        }
    });
    server.push(vec![
        (
            0,
            sse(json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": {
                    "type": "message",
                    "id": "msg_1",
                    "status": "in_progress",
                    "role": "assistant",
                    "content": []
                }
            })),
        ),
        (
            0,
            sse(json!({
                "type": "response.output_text.delta",
                "output_index": 0,
                "delta": "Reading."
            })),
        ),
        (
            0,
            sse(json!({
                "type": "response.output_item.added",
                "output_index": 1,
                "item": {
                    "type": "function_call",
                    "id": "fc_1",
                    "call_id": "call_1",
                    "name": "Read",
                    "arguments": "",
                    "status": "in_progress"
                }
            })),
        ),
        (
            0,
            sse(json!({
                "type": "response.function_call_arguments.delta",
                "output_index": 1,
                "delta": "{\"path\":\"note.txt\"}"
            })),
        ),
        (0, sse(first_completed)),
    ]);
    let second_completed = json!({
        "type": "response.completed",
        "response": {
            "id": "resp_2",
            "status": "completed",
            "output": [{
                "type": "message",
                "id": "msg_2",
                "status": "completed",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "Done.", "annotations": [] }]
            }],
            "usage": {
                "input_tokens": 140,
                "output_tokens": 5,
                "total_tokens": 145,
                "input_tokens_details": { "cached_tokens": 120 }
            }
        }
    });
    server.push(vec![
        (
            0,
            sse(json!({
                "type": "response.output_text.delta",
                "output_index": 0,
                "delta": "Done."
            })),
        ),
        (0, sse(second_completed)),
    ]);

    let env = setup(&server, "openai_responses", &[("note.txt", "hello\n")]).await;
    let handle = spawn(&env, "main", None).await;
    let mut events = handle.subscribe();
    handle
        .send(Command::Input {
            parts: vec![Part::text("read note.txt")],
        })
        .await
        .unwrap();
    let (_, reason) = collect_turn(&mut events, 10).await;
    assert_eq!(reason, TurnFinishReason::Completed);

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].0, "/v1/responses");
    let first: Value = serde_json::from_str(&requests[0].1).unwrap();
    let second: Value = serde_json::from_str(&requests[1].1).unwrap();
    assert_eq!(first["instructions"], second["instructions"]);
    assert_eq!(first["tools"], second["tools"]);
    let first_input = first["input"].as_array().unwrap();
    let second_input = second["input"].as_array().unwrap();
    let prefix = Value::Array(second_input[..first_input.len()].to_vec());
    assert_eq!(
        serde_json::to_string(&Value::Array(first_input.clone())).unwrap(),
        serde_json::to_string(&prefix).unwrap()
    );
    let function_output = second_input.last().unwrap();
    assert_eq!(function_output["type"], "function_call_output");
    assert_eq!(function_output["call_id"], "call_1");
    assert!(
        function_output["output"]
            .as_str()
            .unwrap()
            .contains("hello")
    );
}

#[tokio::test]
async fn resumed_session_replays_same_prefix_and_does_not_retry_tools() {
    let server = MockServer::start().await;
    server.push(vec![
        (0, chat_text("answer one")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 10,
                    "completion_tokens": 2,
                    "total_tokens": 12
                }),
            ),
        ),
        (0, done()),
    ]);
    server.push(vec![
        (0, chat_text("answer two")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 20,
                    "completion_tokens": 2,
                    "total_tokens": 22
                }),
            ),
        ),
        (0, done()),
    ]);

    let env = setup(&server, "openai_chat", &[]).await;
    let handle = spawn(&env, "main", None).await;
    let mut events = handle.subscribe();
    handle
        .send(Command::Input {
            parts: vec![Part::text("hello")],
        })
        .await
        .unwrap();
    let _ = collect_turn(&mut events, 10).await;
    let session_id = handle.session_id.clone();
    handle.send(Command::Shutdown).await.unwrap();

    let resumed = env.store.get_session(&session_id).await.unwrap().unwrap();
    let profile = env.config.default_model().unwrap().clone();
    let handle = Agent::spawn(SpawnOptions {
        cwd: env.cwd.clone(),
        profile,
        session: Some(resumed),
        title: None,
        kind: "main".to_string(),
        observer_session: None,
        config: env.config.clone(),
        store: env.store.clone(),
        attachments: env.attachments.clone(),
    })
    .await
    .unwrap();
    let mut events = handle.subscribe();
    handle
        .send(Command::Input {
            parts: vec![Part::text("again")],
        })
        .await
        .unwrap();
    let (_, reason) = collect_turn(&mut events, 10).await;
    assert_eq!(reason, TurnFinishReason::Completed);

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let first: Value = serde_json::from_str(&requests[0].1).unwrap();
    let second: Value = serde_json::from_str(&requests[1].1).unwrap();
    let first_messages = first["messages"].as_array().unwrap();
    let second_messages = second["messages"].as_array().unwrap();
    let prefix = Value::Array(second_messages[..first_messages.len()].to_vec());
    assert_eq!(
        serde_json::to_string(&Value::Array(first_messages.clone())).unwrap(),
        serde_json::to_string(&prefix).unwrap()
    );
    assert_eq!(
        second_messages.last().unwrap()["content"],
        "again",
        "resumed session appends new input"
    );
}

#[tokio::test]
async fn multi_agent_instances_run_independently() {
    let server = MockServer::start().await;
    for _ in 0..2 {
        server.push(vec![
            (0, chat_text("ok")),
            (
                0,
                chat_finish(
                    "stop",
                    json!({
                        "prompt_tokens": 10,
                        "completion_tokens": 2,
                        "total_tokens": 12
                    }),
                ),
            ),
            (0, done()),
        ]);
    }

    let env = setup(&server, "openai_chat", &[]).await;
    let first = spawn(&env, "main", None).await;
    let second = spawn(&env, "main", None).await;
    assert_ne!(first.session_id, second.session_id);
    let mut first_events = first.subscribe();
    let mut second_events = second.subscribe();
    first
        .send(Command::Input {
            parts: vec![Part::text("one")],
        })
        .await
        .unwrap();
    second
        .send(Command::Input {
            parts: vec![Part::text("two")],
        })
        .await
        .unwrap();
    let (first_done, second_done) = tokio::join!(
        collect_turn(&mut first_events, 10),
        collect_turn(&mut second_events, 10)
    );
    assert_eq!(first_done.1, TurnFinishReason::Completed);
    assert_eq!(second_done.1, TurnFinishReason::Completed);
    assert!(first_done.0.iter().any(|event| matches!(
        &event.kind,
        AgentEventKind::AssistantMessage { text, .. } if text == "ok"
    )));
    assert!(second_done.0.iter().any(|event| matches!(
        &event.kind,
        AgentEventKind::AssistantMessage { text, .. } if text == "ok"
    )));
}

#[tokio::test]
async fn duplex_observes_main_without_injecting_history() {
    let server = MockServer::start().await;
    // Main agent answer.
    server.push(vec![
        (0, chat_text("main answer")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 10,
                    "completion_tokens": 2,
                    "total_tokens": 12
                }),
            ),
        ),
        (0, done()),
    ]);
    // Duplex answer.
    server.push(vec![
        (0, chat_text("duplex answer")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 10,
                    "completion_tokens": 2,
                    "total_tokens": 12
                }),
            ),
        ),
        (0, done()),
    ]);

    let env = setup(&server, "openai_chat", &[]).await;
    let main = spawn(&env, "main", None).await;
    let mut main_events = main.subscribe();
    main.send(Command::Input {
        parts: vec![Part::text("main task")],
    })
    .await
    .unwrap();
    let _ = collect_turn(&mut main_events, 10).await;

    let duplex = spawn(&env, "duplex", Some(main.session_id.clone())).await;
    let mut duplex_events = duplex.subscribe();
    duplex
        .send(Command::Input {
            parts: vec![Part::text("what is the main agent doing?")],
        })
        .await
        .unwrap();
    let _ = collect_turn(&mut duplex_events, 10).await;

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let duplex_request: Value = serde_json::from_str(&requests[1].1).unwrap();
    let duplex_text = serde_json::to_string(&duplex_request).unwrap();
    assert!(!duplex_text.contains("main answer"));
    assert!(duplex_text.contains("InspectAgent"));
    assert!(duplex_text.contains("Seed Duplex"));
}

#[tokio::test]
async fn stop_keeps_pending_messages_without_new_request() {
    let server = MockServer::start().await;
    server.push(vec![
        (0, chat_text("working")),
        (
            5000,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 10,
                    "completion_tokens": 1,
                    "total_tokens": 11
                }),
            ),
        ),
        (0, done()),
    ]);
    server.push(vec![
        (0, chat_text("resumed")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 20,
                    "completion_tokens": 1,
                    "total_tokens": 21
                }),
            ),
        ),
        (0, done()),
    ]);

    let env = setup(&server, "openai_chat", &[]).await;
    let handle = spawn(&env, "main", None).await;
    let mut events = handle.subscribe();
    handle
        .send(Command::Input {
            parts: vec![Part::text("start")],
        })
        .await
        .unwrap();
    loop {
        match events.recv().await.unwrap().kind {
            AgentEventKind::AssistantDelta { text } if text == "working" => break,
            _ => continue,
        }
    }
    handle
        .send(Command::Input {
            parts: vec![Part::text("queued during stop")],
        })
        .await
        .unwrap();
    loop {
        match events.recv().await.unwrap().kind {
            AgentEventKind::Queued { .. } => break,
            _ => continue,
        }
    }
    handle.send(Command::Stop).await.unwrap();
    let (_, reason) = collect_turn(&mut events, 10).await;
    assert_eq!(reason, TurnFinishReason::Stopped);
    assert_eq!(server.requests().len(), 1, "stop must not request again");

    handle
        .send(Command::Input {
            parts: vec![Part::text("continue")],
        })
        .await
        .unwrap();
    let (_, reason) = collect_turn(&mut events, 10).await;
    assert_eq!(reason, TurnFinishReason::Completed);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let second: Value = serde_json::from_str(&requests[1].1).unwrap();
    let users: Vec<&Value> = second["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .collect();
    let texts: Vec<&str> = users
        .iter()
        .map(|message| message["content"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["start", "queued during stop", "continue"]);
}

#[tokio::test]
async fn sends_native_image_content_to_chat_completions() {
    let server = MockServer::start().await;
    server.push(vec![
        (0, chat_text("image seen")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 30,
                    "completion_tokens": 2,
                    "total_tokens": 32
                }),
            ),
        ),
        (0, done()),
    ]);

    let env = setup(&server, "openai_chat", &[]).await;
    std::fs::write(env.cwd.join("pixel.png"), PNG_1X1).unwrap();
    let handle = spawn(&env, "main", None).await;
    let image = env
        .attachments
        .import_path(&handle.session_id, &env.cwd.join("pixel.png"), true)
        .await
        .unwrap();
    let mut events = handle.subscribe();
    handle
        .send(Command::Input {
            parts: vec![Part::text("what is this?"), image],
        })
        .await
        .unwrap();
    let (_, reason) = collect_turn(&mut events, 10).await;
    assert_eq!(reason, TurnFinishReason::Completed);

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_str(&requests[0].1).unwrap();
    let messages = body["messages"].as_array().unwrap();
    let user = messages
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap();
    let content = user["content"].as_array().unwrap();
    let image = content
        .iter()
        .find(|part| part["type"] == "image_url")
        .unwrap();
    let url = image["image_url"]["url"].as_str().unwrap();
    assert!(url.starts_with("data:image/png;base64,"), "{url}");
    assert_eq!(content[0]["type"], "text");
}

#[tokio::test]
async fn duplex_inspects_main_only_on_demand() {
    let server = MockServer::start().await;
    server.push(vec![
        (0, chat_text("main answer")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 10,
                    "completion_tokens": 2,
                    "total_tokens": 12
                }),
            ),
        ),
        (0, done()),
    ]);
    server.push(vec![
        (
            0,
            chat_tool_call("call_inspect", "InspectAgent", "{\"limit\":10}"),
        ),
        (
            0,
            chat_finish(
                "tool_calls",
                json!({
                    "prompt_tokens": 20,
                    "completion_tokens": 5,
                    "total_tokens": 25
                }),
            ),
        ),
        (0, done()),
    ]);
    server.push(vec![
        (0, chat_text("duplex answer")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 40,
                    "completion_tokens": 2,
                    "total_tokens": 42
                }),
            ),
        ),
        (0, done()),
    ]);

    let env = setup(&server, "openai_chat", &[]).await;
    let main = spawn(&env, "main", None).await;
    let mut main_events = main.subscribe();
    main.send(Command::Input {
        parts: vec![Part::text("main task")],
    })
    .await
    .unwrap();
    let _ = collect_turn(&mut main_events, 10).await;

    let duplex = spawn(&env, "duplex", Some(main.session_id.clone())).await;
    let mut duplex_events = duplex.subscribe();
    duplex
        .send(Command::Input {
            parts: vec![Part::text("what is the main agent doing?")],
        })
        .await
        .unwrap();
    let (events, reason) = collect_turn(&mut duplex_events, 10).await;
    assert_eq!(reason, TurnFinishReason::Completed);
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        AgentEventKind::ToolFinished { name, is_error: false, .. } if name == "InspectAgent"
    )));

    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let first_duplex =
        serde_json::to_string(&serde_json::from_str::<Value>(&requests[1].1).unwrap()).unwrap();
    assert!(!first_duplex.contains("main answer"));
    let second_duplex =
        serde_json::to_string(&serde_json::from_str::<Value>(&requests[2].1).unwrap()).unwrap();
    assert!(second_duplex.contains("main answer"));
}

#[tokio::test]
async fn resume_marks_unfinished_tool_calls_without_retrying_them() {
    let server = MockServer::start().await;
    server.push(vec![
        (0, chat_text("recovered")),
        (
            0,
            chat_finish(
                "stop",
                json!({
                    "prompt_tokens": 50,
                    "completion_tokens": 2,
                    "total_tokens": 52
                }),
            ),
        ),
        (0, done()),
    ]);

    let env = setup(&server, "openai_chat", &[("note.txt", "hello\n")]).await;
    let session_id = "crashed-session";
    env.store
        .create_session(NewSession {
            id: session_id.to_string(),
            title: "crashed".to_string(),
            cwd: env.cwd.to_string_lossy().to_string(),
            profile: "mock".to_string(),
            protocol: "openai_chat".to_string(),
            system_prompt: "recovery system prompt".to_string(),
            kind: "main".to_string(),
            observer_session: None,
        })
        .await
        .unwrap();
    env.store
        .append_event(
            session_id,
            "user_message",
            &json!({ "parts": [{ "type": "text", "text": "do work" }] }),
        )
        .await
        .unwrap();

    let read_call = ToolCall {
        id: "call_read".to_string(),
        name: "Read".to_string(),
        arguments: json!({ "path": "note.txt" }),
        raw_arguments: Some("{\"path\":\"note.txt\"}".to_string()),
    };
    let shell_call = ToolCall {
        id: "call_shell".to_string(),
        name: "Shell".to_string(),
        arguments: json!({ "command": "Write-Output should-not-run" }),
        raw_arguments: Some("{\"command\":\"Write-Output should-not-run\"}".to_string()),
    };
    let assistant = AssistantRecord {
        protocol: Protocol::OpenAiChat,
        raw: json!({
            "role": "assistant",
            "content": null,
            "tool_calls": [
                {
                    "id": "call_read",
                    "type": "function",
                    "function": { "name": "Read", "arguments": "{\"path\":\"note.txt\"}" }
                },
                {
                    "id": "call_shell",
                    "type": "function",
                    "function": { "name": "Shell", "arguments": "{\"command\":\"Write-Output should-not-run\"}" }
                }
            ]
        }),
        text: String::new(),
        reasoning: None,
        tool_calls: vec![read_call.clone(), shell_call],
        usage: Usage::default(),
        finish_reason: Some("tool_calls".to_string()),
    };
    env.store
        .append_event(
            session_id,
            "assistant_message",
            &serde_json::to_value(&assistant).unwrap(),
        )
        .await
        .unwrap();
    let read_result = ToolResultRecord {
        call_id: "call_read".to_string(),
        name: "Read".to_string(),
        parts: vec![Part::text("     1\thello")],
        is_error: false,
        duration_ms: 1,
    };
    env.store
        .append_event(
            session_id,
            "tool_result",
            &serde_json::to_value(&read_result).unwrap(),
        )
        .await
        .unwrap();

    let session = env.store.get_session(session_id).await.unwrap().unwrap();
    let profile = env.config.default_model().unwrap().clone();
    let handle = Agent::spawn(SpawnOptions {
        cwd: env.cwd.clone(),
        profile,
        session: Some(session),
        title: None,
        kind: "main".to_string(),
        observer_session: None,
        config: env.config.clone(),
        store: env.store.clone(),
        attachments: env.attachments.clone(),
    })
    .await
    .unwrap();

    let stored = env.store.load_events(session_id).await.unwrap();
    let tool_results: Vec<ToolResultRecord> = stored
        .iter()
        .filter(|event| event.kind == "tool_result")
        .map(|event| serde_json::from_value(event.payload.clone()).unwrap())
        .collect();
    assert_eq!(tool_results.len(), 2);
    let shell_result = tool_results
        .iter()
        .find(|record| record.call_id == "call_shell")
        .unwrap();
    assert!(shell_result.is_error);
    assert!(parts_text(&shell_result.parts).contains("没有记录结果"));

    let mut events = handle.subscribe();
    handle
        .send(Command::Input {
            parts: vec![Part::text("continue")],
        })
        .await
        .unwrap();
    let (events, reason) = collect_turn(&mut events, 10).await;
    assert_eq!(reason, TurnFinishReason::Completed);
    assert!(!events.iter().any(|event| matches!(
        &event.kind,
        AgentEventKind::ToolStarted { name, .. } if name == "Shell"
    )));

    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_str(&requests[0].1).unwrap();
    let tool_messages: Vec<&Value> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect();
    assert_eq!(tool_messages.len(), 2);
    assert_eq!(tool_messages[1]["tool_call_id"], "call_shell");
    assert!(
        tool_messages[1]["content"]
            .as_str()
            .unwrap()
            .contains("没有记录结果")
    );
}

const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];
