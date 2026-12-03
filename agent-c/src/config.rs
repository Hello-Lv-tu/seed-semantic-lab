use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Protocol {
    #[serde(
        rename = "openai_chat",
        alias = "openai",
        alias = "chat_completions",
        alias = "openai-chat"
    )]
    OpenAiChat,
    #[serde(
        rename = "openai_responses",
        alias = "responses",
        alias = "openai-responses"
    )]
    OpenAiResponses,
    #[serde(rename = "anthropic_messages", alias = "anthropic", alias = "messages")]
    AnthropicMessages,
    #[serde(rename = "gemini", alias = "google")]
    Gemini,
}

impl Protocol {
    pub fn label(self) -> &'static str {
        match self {
            Protocol::OpenAiChat => "openai_chat",
            Protocol::OpenAiResponses => "openai_responses",
            Protocol::AnthropicMessages => "anthropic_messages",
            Protocol::Gemini => "gemini",
        }
    }

    pub fn default_api_key_env(self) -> &'static str {
        match self {
            Protocol::OpenAiChat | Protocol::OpenAiResponses => "OPENAI_API_KEY",
            Protocol::AnthropicMessages => "ANTHROPIC_API_KEY",
            Protocol::Gemini => "GEMINI_API_KEY",
        }
    }

    pub fn implemented(self) -> bool {
        matches!(self, Protocol::OpenAiChat | Protocol::OpenAiResponses)
    }
}

fn default_context_window() -> u64 {
    128_000
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelProfile {
    pub name: String,
    pub protocol: Protocol,
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default = "default_context_window")]
    pub context_window: u64,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub supports_images: bool,
    #[serde(default)]
    pub include_encrypted_reasoning: bool,
    #[serde(default)]
    pub cache_key: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub params: BTreeMap<String, serde_json::Value>,
}

impl ModelProfile {
    pub fn api_key(&self) -> Result<Option<String>> {
        if let Some(env_name) = &self.api_key_env {
            return match std::env::var(env_name) {
                Ok(value) if !value.trim().is_empty() => Ok(Some(value)),
                _ => bail!(
                    "模型 `{}` 要求环境变量 `{}`，但它未设置或为空",
                    self.name,
                    env_name
                ),
            };
        }
        if let Some(key) = &self.api_key
            && !key.trim().is_empty()
        {
            return Ok(Some(key.clone()));
        }
        let fallback = self.protocol.default_api_key_env();
        if let Ok(value) = std::env::var(fallback)
            && !value.trim().is_empty()
        {
            return Ok(Some(value));
        }
        if is_local_base_url(&self.base_url) {
            return Ok(None);
        }
        bail!(
            "模型 `{}` 未配置 API Key。请设置环境变量 `{}`，或在配置中填写 api_key_env/api_key",
            self.name,
            fallback
        )
    }

    pub fn normalized_base_url(&self) -> String {
        self.base_url.trim_end_matches('/').to_string()
    }

    pub fn endpoint(&self) -> String {
        let base = self.normalized_base_url();
        match self.protocol {
            Protocol::OpenAiChat => {
                if base.ends_with("/chat/completions") {
                    base
                } else {
                    format!("{base}/chat/completions")
                }
            }
            Protocol::OpenAiResponses => {
                if base.ends_with("/responses") {
                    base
                } else {
                    format!("{base}/responses")
                }
            }
            Protocol::AnthropicMessages => {
                if base.ends_with("/messages") {
                    base
                } else {
                    format!("{base}/messages")
                }
            }
            Protocol::Gemini => base,
        }
    }
}

pub fn is_local_base_url(base_url: &str) -> bool {
    let lower = base_url.to_ascii_lowercase();
    lower.contains("127.0.0.1")
        || lower.contains("localhost")
        || lower.contains("[::1]")
        || lower.contains("0.0.0.0")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct CoreConfig {
    pub max_concurrency: usize,
    pub shell_timeout_ms: u64,
    pub tool_output_bytes: usize,
    pub max_read_lines: usize,
    pub log: String,
    pub proxy: Option<String>,
    pub thread_count: usize,
    pub semantic_graph: bool,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            max_concurrency: 4,
            shell_timeout_ms: 120_000,
            tool_output_bytes: 64 * 1024,
            max_read_lines: 2_000,
            log: "warn".to_string(),
            proxy: None,
            thread_count: 0,
            semantic_graph: false,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DefaultsConfig {
    pub model: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub core: CoreConfig,
    pub defaults: DefaultsConfig,
    pub models: Vec<ModelProfile>,
}

impl Config {
    pub fn from_toml_str(text: &str) -> Result<Self> {
        let config: Config = toml::from_str(text).context("解析 TOML 配置失败")?;
        config.validate()?;
        Ok(config)
    }

    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("创建配置目录失败: {}", parent.display()))?;
            }
            std::fs::write(path, DEFAULT_CONFIG)
                .with_context(|| format!("写入默认配置失败: {}", path.display()))?;
        }
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("读取配置失败: {}", path.display()))?;
        let config = Config::from_toml_str(&text)
            .with_context(|| format!("配置文件: {}", path.display()))?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        if self.models.is_empty() {
            bail!("配置中没有模型。请在 [[models]] 中至少定义一个模型");
        }
        let mut names = std::collections::BTreeSet::new();
        for model in &self.models {
            if model.name.trim().is_empty() {
                bail!("模型 name 不能为空");
            }
            if model.model.trim().is_empty() {
                bail!("模型 `{}` 的 model 不能为空", model.name);
            }
            if model.base_url.trim().is_empty() {
                bail!("模型 `{}` 的 base_url 不能为空", model.name);
            }
            if !names.insert(model.name.clone()) {
                bail!("模型名称重复: {}", model.name);
            }
            if model.context_window < 1024 {
                bail!("模型 `{}` 的 context_window 过小", model.name);
            }
            if let Some(max) = model.max_output_tokens
                && max == 0
            {
                bail!("模型 `{}` 的 max_output_tokens 必须大于 0", model.name);
            }
        }
        if let Some(default_name) = &self.defaults.model {
            self.model(default_name)?;
        }
        if self.core.max_concurrency == 0 {
            bail!("core.max_concurrency 必须大于 0");
        }
        if self.core.shell_timeout_ms == 0 {
            bail!("core.shell_timeout_ms 必须大于 0");
        }
        Ok(())
    }

    pub fn model(&self, name: &str) -> Result<&ModelProfile> {
        self.models
            .iter()
            .find(|m| m.name == name)
            .with_context(|| format!("找不到模型配置: {name}"))
    }

    pub fn default_model(&self) -> Result<&ModelProfile> {
        if let Some(name) = &self.defaults.model {
            return self.model(name);
        }
        self.models
            .first()
            .context("配置中没有模型，请在 [[models]] 中定义模型")
    }

    pub fn redacted_toml(&self) -> Result<String> {
        let mut copy = self.clone();
        for model in &mut copy.models {
            if model.api_key.is_some() {
                model.api_key = Some("***".to_string());
            }
        }
        toml::to_string_pretty(&copy).context("序列化配置失败")
    }
}

#[derive(Clone, Debug)]
pub struct Paths {
    pub home: PathBuf,
    pub config: PathBuf,
    pub db: PathBuf,
    pub attachments: PathBuf,
}

impl Paths {
    pub fn resolve(
        config_override: Option<PathBuf>,
        home_override: Option<PathBuf>,
    ) -> Result<Self> {
        let home = if let Some(home) = home_override {
            home
        } else if let Ok(home) = std::env::var("SEED_HOME") {
            PathBuf::from(home)
        } else {
            dirs::home_dir()
                .context("无法确定用户主目录，请设置 SEED_HOME")?
                .join(".seed")
        };
        std::fs::create_dir_all(&home)
            .with_context(|| format!("创建 Seed 数据目录失败: {}", home.display()))?;
        let config = config_override.unwrap_or_else(|| home.join("config.toml"));
        let db = home.join("seed.db");
        let attachments = home.join("attachments");
        std::fs::create_dir_all(&attachments)
            .with_context(|| format!("创建附件目录失败: {}", attachments.display()))?;
        Ok(Self {
            home,
            config,
            db,
            attachments,
        })
    }
}

pub const DEFAULT_CONFIG: &str = r#"# Seed 配置
# API Key 优先从环境变量读取，不要把真实密钥提交到仓库。

[core]
# Read/Grep/Glob 的最大并发数（Write/Edit/Shell 始终串行）
max_concurrency = 4
shell_timeout_ms = 120000
tool_output_bytes = 65536
max_read_lines = 2000
log = "warn"
# proxy = "http://127.0.0.1:7897"
# thread_count = 0

[defaults]
model = "openai"

[[models]]
name = "openai"
protocol = "openai_chat"
base_url = "https://api.openai.com/v1"
model = "gpt-4.1"
api_key_env = "OPENAI_API_KEY"
context_window = 200000
max_output_tokens = 16384
supports_images = true

# OpenAI Responses 示例：
# [[models]]
# name = "openai-responses"
# protocol = "openai_responses"
# base_url = "https://api.openai.com/v1"
# model = "gpt-5"
# api_key_env = "OPENAI_API_KEY"
# context_window = 200000
# max_output_tokens = 16384
# supports_images = true
# reasoning_effort = "medium"
# include_encrypted_reasoning = true

# 兼容 OpenAI Chat Completions 的服务示例：
# [[models]]
# name = "deepseek"
# protocol = "openai_chat"
# base_url = "https://api.deepseek.com/v1"
# model = "deepseek-chat"
# api_key_env = "DEEPSEEK_API_KEY"
# context_window = 131072
# max_output_tokens = 8192
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_config() {
        let config = Config::from_toml_str(DEFAULT_CONFIG).unwrap();
        assert_eq!(config.models.len(), 1);
        assert_eq!(config.default_model().unwrap().name, "openai");
    }

    #[test]
    fn rejects_duplicate_models() {
        let text = r#"
[[models]]
name = "a"
protocol = "openai_chat"
base_url = "http://localhost"
model = "m"

[[models]]
name = "a"
protocol = "openai_chat"
base_url = "http://localhost"
model = "m"
"#;
        assert!(Config::from_toml_str(text).is_err());
    }
}
