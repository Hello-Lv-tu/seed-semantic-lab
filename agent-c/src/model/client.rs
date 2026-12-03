use crate::attachment::AttachmentStore;
use crate::config::{ModelProfile, Protocol};
use crate::model::openai_chat::ChatParser;
use crate::model::openai_responses::ResponsesParser;
use crate::model::sse::{SseDecoder, SseEvent};
use crate::model::types::{AssistantRecord, ModelDelta, RequestContext};
use crate::model::{ProtocolParser, openai_chat, openai_responses};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use reqwest::Response;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

pub struct ModelStream {
    pub deltas: mpsc::Receiver<ModelDelta>,
    pub completion: oneshot::Receiver<Result<AssistantRecord>>,
}

pub struct ModelClient {
    http: reqwest::Client,
    profile: ModelProfile,
    attachments: Arc<AttachmentStore>,
    session_id: String,
}

impl ModelClient {
    pub fn new(
        profile: ModelProfile,
        attachments: Arc<AttachmentStore>,
        session_id: String,
        proxy: Option<&str>,
    ) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .user_agent(format!("seed/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .pool_idle_timeout(Duration::from_secs(90));
        if let Some(proxy) = proxy {
            builder = builder.proxy(
                reqwest::Proxy::all(proxy).with_context(|| format!("无效的代理地址: {proxy}"))?,
            );
        }
        let http = builder.build().context("创建 HTTP 客户端失败")?;
        Ok(Self {
            http,
            profile,
            attachments,
            session_id,
        })
    }

    pub fn profile(&self) -> &ModelProfile {
        &self.profile
    }

    pub async fn open(
        &self,
        ctx: &RequestContext,
        cancel: CancellationToken,
    ) -> Result<ModelStream> {
        if !self.profile.protocol.implemented() {
            bail!(
                "协议 `{}` 尚未实现；当前支持 openai_chat 与 openai_responses",
                self.profile.protocol.label()
            );
        }

        let body = match self.profile.protocol {
            Protocol::OpenAiChat => {
                openai_chat::build_request(&self.profile, ctx, &self.attachments, &self.session_id)
                    .await?
            }
            Protocol::OpenAiResponses => {
                openai_responses::build_request(
                    &self.profile,
                    ctx,
                    &self.attachments,
                    &self.session_id,
                )
                .await?
            }
            _ => unreachable!(),
        };

        let body_bytes = serde_json::to_vec(&body).context("序列化模型请求失败")?;
        tracing::debug!(
            model = %self.profile.model,
            protocol = %self.profile.protocol.label(),
            messages = ctx.message_count(),
            tools = ctx.tool_count(),
            request_bytes = body_bytes.len(),
            "发送模型请求"
        );

        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        if let Ok(Some(key)) = self.profile.api_key() {
            let value = HeaderValue::from_str(&format!("Bearer {key}"))
                .context("API Key 包含非法 HTTP 头字符")?;
            headers.insert(AUTHORIZATION, value);
        }
        for (name, value) in &self.profile.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .with_context(|| format!("非法请求头名称: {name}"))?;
            let value =
                HeaderValue::from_str(value).with_context(|| format!("非法请求头值: {name}"))?;
            headers.insert(name, value);
        }

        let url = self.profile.endpoint();
        let request = self
            .http
            .post(&url)
            .headers(headers)
            .body(body_bytes)
            .send();
        let response = tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("模型请求已取消"),
            response = request => response.with_context(|| format!("请求模型失败: {url}"))?,
        };

        let status = response.status();
        if !status.is_success() {
            let body = read_error_body(response).await;
            let (body, truncated) = crate::util::truncate_bytes(&body, 8 * 1024);
            let suffix = if truncated { " …[截断]" } else { "" };
            bail!("模型请求失败 HTTP {status}: {body}{suffix}");
        }

        let parser: Box<dyn ProtocolParser> = match self.profile.protocol {
            Protocol::OpenAiChat => Box::new(ChatParser::new()),
            Protocol::OpenAiResponses => Box::new(ResponsesParser::new()),
            _ => unreachable!(),
        };

        let (delta_tx, delta_rx) = mpsc::channel(256);
        let (done_tx, done_rx) = oneshot::channel();
        let task_cancel = cancel.child_token();
        tokio::spawn(async move {
            let result = drive_stream(response, task_cancel, parser, delta_tx).await;
            let _ = done_tx.send(result);
        });

        Ok(ModelStream {
            deltas: delta_rx,
            completion: done_rx,
        })
    }
}

async fn read_error_body(response: Response) -> String {
    const CAP: usize = 8 * 1024;
    let mut output = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(Ok(chunk)) = stream.next().await {
        let remaining = CAP.saturating_sub(output.len());
        output.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        if output.len() >= CAP {
            break;
        }
    }
    String::from_utf8_lossy(&output).to_string()
}

async fn drive_stream(
    response: Response,
    cancel: CancellationToken,
    mut parser: Box<dyn ProtocolParser>,
    delta_tx: mpsc::Sender<ModelDelta>,
) -> Result<AssistantRecord> {
    let mut stream = response.bytes_stream();
    let mut decoder = SseDecoder::new();
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => bail!("模型生成已取消"),
            chunk = stream.next() => {
                match chunk {
                    Some(Ok(bytes)) => {
                        let events = decoder.push(&bytes)?;
                        dispatch_events(&mut parser, events, &delta_tx)?;
                    }
                    Some(Err(error)) => bail!("读取模型流失败: {error}"),
                    None => break,
                }
            }
        }
    }
    let events = decoder.flush()?;
    dispatch_events(&mut parser, events, &delta_tx)?;
    parser.finish()
}

fn dispatch_events(
    parser: &mut Box<dyn ProtocolParser>,
    events: Vec<SseEvent>,
    delta_tx: &mpsc::Sender<ModelDelta>,
) -> Result<()> {
    for event in events {
        let mut deltas = Vec::new();
        parser.handle(&event, &mut deltas)?;
        for delta in deltas {
            // Deltas are best-effort UI updates. The final assistant event carries
            // the complete text, so dropping a delta under backpressure is safe.
            let _ = delta_tx.try_send(delta);
        }
    }
    Ok(())
}
