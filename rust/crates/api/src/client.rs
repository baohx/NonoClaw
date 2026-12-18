//! Anthropic Messages API client with streaming. Mirrors `src/services/api/`
//! (`client.ts` for auth/base-URL, `claude.ts` for the streaming consumer).
//!
//! The key faithful details (see `src/services/api/claude.ts`):
//!   * tool_use `input` arrives as a sequence of `input_json_delta.partial_json`
//!     string fragments that must be concatenated and parsed once at block end;
//!   * `usage` appears in both `message_start` and `message_delta` and is
//!     merged with the "keep the positive value" rule (`updateUsage`);
//!   * the per-turn `Usage` is accumulated into a running total across turns.

use std::collections::BTreeMap;

use futures::StreamExt;
use nonoclaw_core::{
    CacheControl, ContentBlock, Error, Message, Result, StopReason, Usage, UsagePart,
};
use serde::{Deserialize, Serialize};

use tokio_util::sync::CancellationToken;

use crate::provider::{
    CapabilityStatus, ProviderCapabilities, ProviderError, ProviderFeature, StreamFailure,
};
use crate::retry::{with_retry_notify, RetryConfig};
use crate::sse::SseParser;

const ANTHROPIC_VERSION: &str = "2023-06-01";
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

/// A system-prompt block (always text, optionally with a cache breakpoint).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemBlock {
    #[serde(rename = "type", default = "default_text")]
    pub kind: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
}

fn default_text() -> String {
    "text".to_string()
}

/// A tool definition sent to the API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolChoice {
    Auto,
    Any,
    Tool { name: String },
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ThinkingConfig {
    /// Adaptive thinking for models that support it.
    Adaptive { type_field: AdaptiveType },
    /// Explicit budget for older models.
    Enabled { budget_tokens: u32 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdaptiveType {
    #[serde(rename = "type")]
    pub kind: String, // "adaptive"
}

impl ThinkingConfig {
    pub fn adaptive() -> Self {
        ThinkingConfig::Adaptive {
            type_field: AdaptiveType {
                kind: "adaptive".into(),
            },
        }
    }
    pub fn enabled(budget_tokens: u32) -> Self {
        ThinkingConfig::Enabled { budget_tokens }
    }
}

/// Parameters for one `messages.create` (streaming) request.
#[derive(Debug, Clone)]
pub struct RequestParams {
    pub model: String,
    pub max_tokens: u32,
    pub system: Vec<SystemBlock>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSchema>,
    pub tool_choice: Option<ToolChoice>,
    pub thinking: Option<ThinkingConfig>,
    /// Provider-neutral reasoning-effort dial chosen by the user for this run
    /// (e.g. `"low"`, `"high"`, `"max"`). Serialized into the per-format field
    /// (`output_config.effort` / `reasoning.effort` / `reasoning_effort` /
    /// `thinkingConfig.thinkingLevel`). `None` leaves the model default.
    pub reasoning_effort: Option<String>,
    pub temperature: Option<f64>,
    pub betas: Vec<String>,
    /// Provider-specific extra body fields, serialized into the OpenAI-format
    /// payload only (e.g. cache hints such as DeepSeek `prompt_cache`). Never
    /// contains prompt content — only static provider flags.
    pub extra_body: Option<serde_json::Value>,
    /// Optional safe trace label used in redacted diagnostics (for example
    /// `sess-abc:turn-3`). It never enables raw prompt persistence.
    pub trace_label: Option<String>,
    /// Stable per-conversation id sent as `x-opencode-session` on OpenCode
    /// Go endpoints (hard requirement there; ignored by other providers).
    pub session_id: Option<String>,
}

/// Events surfaced to the caller as the stream progresses. The final folded
/// result is returned from [`Client::run_turn`]; these events enable live UI
/// (text streaming, tool-call display).
#[derive(Debug, Clone)]
pub enum StreamEvent {
    MessageStart {
        message_id: String,
        /// The model the API actually used (echoed in `message_start.message.model`).
        /// May differ from the requested alias — e.g. a configured alias resolving
        /// to `deepseek-chat` on a third-party endpoint.
        model: String,
        usage: UsagePart,
    },
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        thinking: String,
    },
    /// Emitted when the model finishes its extended-thinking block (the
    /// thinking `content_block_stop`). Distinct from `MessageStop` so UIs can
    /// time thinking separately from the visible text that follows it.
    ThinkingEnd,
    ToolUseStart {
        index: usize,
        id: String,
        name: String,
    },
    ToolUseInputDelta {
        index: usize,
        partial_json: String,
    },
    BlockStop {
        index: usize,
    },
    MessageDelta {
        stop_reason: Option<StopReason>,
        usage: UsagePart,
    },
    MessageStop,
    CapabilityStatus {
        feature: ProviderFeature,
        status: CapabilityStatus,
    },
    RetryScheduled {
        attempt: u32,
        delay_ms: u64,
        error: ProviderError,
    },
    StreamError {
        error: ProviderError,
        partial: TurnOutput,
    },
}

/// The fully-folded result of one streaming turn.
#[derive(Debug, Clone, Default)]
pub struct TurnOutput {
    pub message_id: String,
    /// The real model reported by the API in `message_start` (empty if absent).
    pub model: String,
    pub content: Vec<ContentBlock>,
    pub stop_reason: Option<StopReason>,
    pub usage: Usage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ApiFormat {
    #[default]
    Anthropic,
    OpenAI,
    /// OpenAI Responses API (`/v1/responses`). Used by OpenCode Zen for
    /// GPT / Grok / Muse model families.
    Responses,
    /// Google Gemini native API (`/v1/models/<id>:streamGenerateContent`).
    /// Used by OpenCode Zen for Gemini model families.
    Gemini,
}

impl ApiFormat {
    /// Short label for raw API logs.
    pub fn label(self) -> &'static str {
        match self {
            ApiFormat::Anthropic => "anthropic",
            ApiFormat::OpenAI => "openai",
            ApiFormat::Responses => "responses",
            ApiFormat::Gemini => "gemini",
        }
    }

    pub fn capabilities(self) -> ProviderCapabilities {
        match self {
            ApiFormat::Anthropic => ProviderCapabilities {
                streaming: CapabilityStatus::Supported,
                thinking: CapabilityStatus::Supported,
                cache_usage: CapabilityStatus::Supported,
                prompt_caching: CapabilityStatus::Supported,
                images: CapabilityStatus::Supported,
                tools: CapabilityStatus::Supported,
            },
            ApiFormat::OpenAI => ProviderCapabilities {
                streaming: CapabilityStatus::Supported,
                thinking: CapabilityStatus::Unsupported {
                    reason: "OpenAI Chat Completions does not expose Anthropic thinking blocks",
                },
                // We count cache hits from the provider's usage report
                // (`cached_tokens` / DeepSeek `prompt_cache_hit_tokens`).
                cache_usage: CapabilityStatus::Supported,
                // No `cache_control` wire field in Chat Completions — caching
                // is provider-managed (automatic prefix caches at DeepSeek /
                // vLLM / GLM / Kimi), which our byte-stable payloads feed.
                prompt_caching: CapabilityStatus::Unsupported {
                    reason: "OpenAI Chat Completions relies on provider-managed prefix caching (no explicit breakpoints); payload prefixes are kept byte-stable to maximize hits",
                },
                images: CapabilityStatus::Supported,
                tools: CapabilityStatus::Supported,
            },
            ApiFormat::Responses => ProviderCapabilities {
                streaming: CapabilityStatus::Supported,
                thinking: CapabilityStatus::Supported,
                // Responses API reports cached input tokens in
                // `usage.input_tokens_details.cached_tokens`.
                cache_usage: CapabilityStatus::Supported,
                prompt_caching: CapabilityStatus::Unsupported {
                    reason: "Responses API caching is provider-managed (no explicit breakpoints); payload prefixes are kept byte-stable to maximize hits",
                },
                images: CapabilityStatus::Supported,
                tools: CapabilityStatus::Supported,
            },
            ApiFormat::Gemini => ProviderCapabilities {
                streaming: CapabilityStatus::Supported,
                thinking: CapabilityStatus::Supported,
                cache_usage: CapabilityStatus::Unsupported {
                    reason: "Gemini streamGenerateContent does not report cached token counts",
                },
                prompt_caching: CapabilityStatus::Unsupported {
                    reason: "Gemini implicit caching is provider-managed (no explicit breakpoints); payload prefixes are kept byte-stable to maximize hits",
                },
                images: CapabilityStatus::Supported,
                tools: CapabilityStatus::Supported,
            },
        }
    }
}

/// Split a provider usage report into the Anthropic three-bucket shape the
/// frontend expects (`input` EXCLUDES cache siblings; read/write are
/// siblings). Anthropic rows already arrive in this shape. The OpenAI-style
/// dialects report `prompt_tokens` WITH cached tokens already embedded, so
/// feeding them straight into `input_tokens` double-counts the cached share
/// everywhere the UI sums the three buckets (`base = input + read + write`).
/// Shared by the engine's live event emission, the CLI terminal/REST layers,
/// and the session usage accumulator (#43/#44 in the compaction ratchet
/// chain). Raw dialect numbers stay untouched in `run_outcome` / raw logs.
pub fn normalize_usage_to_anthropic_shape(
    usage: &nonoclaw_core::Usage,
    format: ApiFormat,
) -> nonoclaw_core::Usage {
    match format {
        ApiFormat::Anthropic => usage.clone(),
        _ => {
            let read = usage.cache_read_input_tokens;
            let creation = usage.cache_creation_input_tokens;
            nonoclaw_core::Usage {
                input_tokens: usage.input_tokens.saturating_sub(read + creation),
                output_tokens: usage.output_tokens,
                cache_creation_input_tokens: creation,
                cache_read_input_tokens: read,
            }
        }
    }
}

/// `UsagePart` variant of [`normalize_usage_to_anthropic_shape`] for
/// mid-stream parts (`Option<u64>` fields). Anthropic parts pass through
/// unchanged — its `message_start` legitimately reports input, read, and
/// creation as sibling fields where input already excludes the cache shares.
pub fn normalize_usage_part_to_anthropic_shape(part: &UsagePart, format: ApiFormat) -> UsagePart {
    match format {
        ApiFormat::Anthropic => part.clone(),
        _ => {
            let read = part.cache_read_input_tokens.unwrap_or(0);
            let creation = part.cache_creation_input_tokens.unwrap_or(0);
            UsagePart {
                input_tokens: part
                    .input_tokens
                    .map(|input| input.saturating_sub(read + creation)),
                output_tokens: part.output_tokens,
                cache_creation_input_tokens: part.cache_creation_input_tokens,
                cache_read_input_tokens: part.cache_read_input_tokens,
            }
        }
    }
}

/// Join a provider base URL with its canonical endpoint without duplicating
/// the common `/v1` suffix. Profiles in the wild use both host roots and
/// versioned roots (for example `https://api.anthropic.com/v1`).
/// Extract a leading version segment (`v1`, `v4`, `v3beta`) from a path, if any.
fn leading_version_segment(path: &str) -> Option<&str> {
    let seg = path.split('/').next()?;
    let rest = seg.strip_prefix('v')?;
    let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    // Only letters/digits may follow the version digits (v3beta, v1_0).
    if rest[digits..].chars().all(|c| c.is_ascii_alphanumeric()) {
        Some(seg)
    } else {
        None
    }
}

/// Join a provider base URL with its canonical endpoint without duplicating
/// version segments. Profiles in the wild use host roots and versioned roots
/// (`https://api.anthropic.com/v1`, `https://open.bigmodel.cn/api/paas/v4`).
/// A base ending in any version segment is already the provider's versioned
/// root: append only the endpoint's unversioned path so `/v4` +
/// `v1/chat/completions` yields `/v4/chat/completions`, not `/v4/v1/...`.
fn endpoint_url(base_url: &str, endpoint: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let endpoint = endpoint.trim_start_matches('/');
    if base.ends_with(endpoint) {
        return base.to_string();
    }
    if let Some((_, base_seg)) = base.rsplit_once('/') {
        if leading_version_segment(base_seg).is_some() {
            if let Some(endpoint_version) = leading_version_segment(endpoint) {
                if let Some(after) = endpoint
                    .strip_prefix(endpoint_version)
                    .and_then(|rest| rest.strip_prefix('/'))
                {
                    return format!("{base}/{after}");
                }
            }
        }
    }
    format!("{base}/{endpoint}")
}

/// Gate ④ (transport): refuse plaintext-HTTP base URLs except to loopback,
/// unless the operator explicitly opts out (`NONOCLAW_ALLOW_INSECURE_HTTP=1`)
/// for a corporate gateway. API keys travel in headers; sending them in
/// cleartext on the wire would defeat header/body separation entirely.
/// Loopback stays allowed so local Ollama/vLLM endpoints (`http://localhost:*`)
/// keep working.
fn validate_base_url(base_url: &str) -> Result<()> {
    let url = reqwest::Url::parse(base_url.trim())
        .map_err(|e| Error::Config(format!("invalid provider base_url `{base_url}`: {e}")))?;
    match url.scheme() {
        "https" => Ok(()),
        "http" => {
            // host_str() returns IPv6 with brackets ("[::1]"), so normalize.
            let host = url
                .host_str()
                .unwrap_or("")
                .trim_matches(['[', ']'])
                .to_lowercase();
            let loopback = host == "localhost" || host == "127.0.0.1" || host == "::1";
            if loopback {
                return Ok(());
            }
            if std::env::var_os("NONOCLAW_ALLOW_INSECURE_HTTP").is_some() {
                tracing::warn!(
                    "plaintext HTTP base_url `{base_url}` accepted because NONOCLAW_ALLOW_INSECURE_HTTP is set; \
                     API keys and prompts are NOT encrypted in transit"
                );
                return Ok(());
            }
            Err(Error::Config(format!(
                "refusing plaintext HTTP base_url `{base_url}`: API keys in headers would travel \
                 unencrypted. Use https, a loopback address (localhost/127.0.0.1/::1), or set \
                 NONOCLAW_ALLOW_INSECURE_HTTP=1 to override."
            )))
        }
        other => Err(Error::Config(format!(
            "unsupported provider base_url scheme `{other}` in `{base_url}`"
        ))),
    }
}

pub struct Client {
    http: reqwest::Client,
    api_key: Option<String>,
    auth_token: Option<String>,
    base_url: String,
    retry: RetryConfig,
    format: ApiFormat,
}

/// Maximum idle time between provider stream chunks. Long reasoning turns and
/// proxy buffering can legitimately pause an SSE response for several
/// minutes. A shorter value surfaces as a false "streaming response
/// interrupted" warning even though the provider is still working.
const STREAM_READ_TIMEOUT_SECS: u64 = 900;

impl Client {
    pub fn new(
        api_key: Option<String>,
        auth_token: Option<String>,
        base_url: String,
    ) -> Result<Self> {
        if api_key.is_none() && auth_token.is_none() {
            return Err(Error::Auth(
                "no ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN set".into(),
            ));
        }
        validate_base_url(&base_url)?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("nonoclaw/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(std::time::Duration::from_secs(30))
            // Read (inactivity) timeout, not a total request deadline: an
            // SSE stream with a long native-thinking phase can legitimately
            // run well past 300s while chunks keep arriving; a total timeout
            // kills it mid-flight ("error decoding response body").
            .read_timeout(std::time::Duration::from_secs(STREAM_READ_TIMEOUT_SECS))
            .build()
            .map_err(|e| Error::Network(e.to_string()))?;
        Ok(Client {
            http,
            api_key,
            auth_token,
            base_url,
            retry: RetryConfig::default(),
            format: ApiFormat::default(),
        })
    }

    pub fn with_format(mut self, format: ApiFormat) -> Self {
        self.format = format;
        self
    }

    pub fn api_format(&self) -> ApiFormat {
        self.format
    }

    pub fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities_for_model("")
    }

    /// Provider capabilities can be narrower than the wire format. DeepSeek's
    /// Anthropic-compatible endpoint, for example, does not accept image
    /// content blocks even though native Anthropic does.
    pub fn capabilities_for_model(&self, model: &str) -> ProviderCapabilities {
        let mut capabilities = self.format.capabilities();
        let deepseek_model = model.to_ascii_lowercase().contains("deepseek");
        let deepseek_endpoint = reqwest::Url::parse(&self.base_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .is_some_and(|host| {
                host.eq_ignore_ascii_case("deepseek.com")
                    || host.to_ascii_lowercase().ends_with(".deepseek.com")
            });
        // DeepSeek's *OpenAI Chat Completions* endpoint (`/chat/completions`)
        // supports image_url parts for its vision models (e.g.
        // `deepseek-v4-flash-vision-exp`). Only DeepSeek's *Anthropic-compatible*
        // Messages endpoint (`/v1/messages`) rejects image content blocks.
        // So disable images only when this is a deepseek endpoint routed over
        // the Anthropic wire format; keep them for openai/responses/gemini.
        let deepseek_anthropic_only =
            (deepseek_model || deepseek_endpoint) && matches!(self.format, ApiFormat::Anthropic);
        if deepseek_anthropic_only {
            capabilities.images = CapabilityStatus::Unsupported {
                reason:
                    "DeepSeek Anthropic-compatible endpoint does not accept image content blocks",
            };
        }
        // DeepSeek V4-Pro is text-only on every wire format (only the Flash
        // sibling takes images — docs/deepseek-intel-2026-10.md L149). The
        // OpenAI-wire passthrough would otherwise ship image blocks upstream
        // and die with provider 400s instead of stripping them locally.
        if (deepseek_model || deepseek_endpoint) && {
            let m = model.to_ascii_lowercase();
            m.contains("v4-pro") || m.contains("v4_pro")
        } {
            capabilities.images = CapabilityStatus::Unsupported {
                reason: "DeepSeek V4-Pro is text-only; use deepseek-flash for images".into(),
            };
        }
        capabilities
    }

    fn validate_capabilities(
        &self,
        params: &RequestParams,
    ) -> std::result::Result<(), ProviderError> {
        let capabilities = self.capabilities_for_model(&params.model);
        if params.thinking.is_some() {
            capabilities.require(ProviderFeature::Thinking)?;
        }
        Ok(())
    }

    /// Build a client from the standard environment variables:
    /// `ANTHROPIC_API_KEY` (x-api-key) and/or `ANTHROPIC_AUTH_TOKEN` (Bearer),
    /// `ANTHROPIC_BASE_URL` (default `DEFAULT_BASE_URL`).
    pub fn from_env() -> Result<Self> {
        let api_key = std::env::var("ANTHROPIC_API_KEY").ok();
        let auth_token = std::env::var("ANTHROPIC_AUTH_TOKEN").ok();
        let base_url =
            std::env::var("ANTHROPIC_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.to_string());
        Self::new(api_key, auth_token, base_url)
    }

    /// The configured base URL (for per-run Client comparison).
    pub fn base_url(&self) -> &str {
        &self.base_url
    }
    /// The configured API key, if any.
    pub fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref()
    }

    pub fn with_retry(mut self, retry: RetryConfig) -> Self {
        self.retry = retry;
        self
    }

    fn build_request(
        &self,
        params: &RequestParams,
    ) -> Result<(reqwest::RequestBuilder, Option<RawApiLogger>)> {
        let (url, body) = match self.format {
            ApiFormat::Anthropic => {
                let body = serialize_body_anthropic(params)?;
                dump_prompt_anthropic(params, &body);
                let url = endpoint_url(&self.base_url, "v1/messages");
                (url, body)
            }
            ApiFormat::OpenAI => {
                let body = serialize_body_openai(params)?;
                dump_prompt_openai(params, &body);
                let url = endpoint_url(&self.base_url, "v1/chat/completions");
                (url, body)
            }
            ApiFormat::Responses => {
                let body = serialize_body_responses(params)?;
                dump_prompt_openai(params, &body);
                let url = endpoint_url(&self.base_url, "v1/responses");
                (url, body)
            }
            ApiFormat::Gemini => {
                let body = serialize_body_gemini(params)?;
                dump_prompt_openai(params, &body);
                // Gemini native: POST /v1/models/<model>:streamGenerateContent
                let base = self.base_url.trim().trim_end_matches('/');
                let url = if base.contains("streamGenerateContent") {
                    base.to_string()
                } else if base.ends_with("/v1")
                    || base.ends_with("/v1beta")
                    || base.contains("/v1/")
                    || base.contains("/v1beta/")
                {
                    format!("{}/models/{}:streamGenerateContent", base, params.model)
                } else {
                    format!("{}/v1/models/{}:streamGenerateContent", base, params.model)
                };
                (url, body)
            }
        };
        // Write full raw context to .nonoclaw/logs/ for inspection.
        write_prompt_log(params, &body, &url);
        // Raw API logging is a separate, unredacted, opt-in channel.
        let logger = RawApiLogger::create(params, &url, &body, self.format.label());
        let mut req = self
            .http
            .post(url)
            .header("content-type", "application/json");
        match self.format {
            ApiFormat::Anthropic => {
                req = req.header("anthropic-version", ANTHROPIC_VERSION);
                if let Some(key) = &self.api_key {
                    req = req.header("x-api-key", key);
                }
                if let Some(token) = &self.auth_token {
                    req = req.header("authorization", format!("Bearer {token}"));
                }
                if !params.betas.is_empty() {
                    req = req.header("anthropic-beta", params.betas.join(","));
                }
            }
            ApiFormat::OpenAI => {
                if let Some(key) = &self.api_key {
                    req = req.header("Authorization", format!("Bearer {key}"));
                }
            }
            ApiFormat::Responses => {
                if let Some(key) = &self.api_key {
                    req = req.header("Authorization", format!("Bearer {key}"));
                }
            }
            ApiFormat::Gemini => {
                if let Some(key) = &self.api_key {
                    req = req.header("x-goog-api-key", key);
                }
            }
        }
        // OpenCode Go endpoints hard-require a stable per-conversation id
        // (`x-opencode-session`) for routing; other providers ignore it.
        if self.base_url.contains("opencode.ai/zen/go")
            || self.base_url.contains("opencode.ai/inference/go")
        {
            let session = params.session_id.as_deref().unwrap_or("nonoclaw");
            req = req.header("x-opencode-session", session);
        }
        Ok((req.body(body), logger))
    }

    /// Build + send one streaming request, returning the live response on 2xx
    /// or a classified [`Error`] otherwise. Retried by [`Self::run_turn`].
    /// On success, an optional raw-API logger is attached (only when
    /// `NONOCLAW_RAW_API_LOG` is enabled) so the stream fold can capture the
    /// raw SSE frames and final usage.
    /// Send one tiny liveness request and return the raw HTTP status plus a
    /// short provider snippet. Used by model health probes: no SSE parsing,
    /// no retry, and the original status code (401/402/404/429/…) and
    /// provider message survive to the caller.
    pub async fn probe_liveness(&self, model: &str, max_tokens: u32) -> Result<(u16, String)> {
        let (url, body) = match self.format {
            ApiFormat::Anthropic => (
                endpoint_url(&self.base_url, "v1/messages"),
                serde_json::to_string(&serde_json::json!({
                    "model": model,
                    "max_tokens": max_tokens,
                    "messages": [{"role": "user", "content": "hi"}],
                }))?,
            ),
            ApiFormat::OpenAI => (
                endpoint_url(&self.base_url, "v1/chat/completions"),
                serde_json::to_string(&serde_json::json!({
                    "model": model,
                    "max_tokens": max_tokens,
                    "messages": [{"role": "user", "content": "hi"}],
                }))?,
            ),
            ApiFormat::Responses => (
                endpoint_url(&self.base_url, "v1/responses"),
                serde_json::to_string(&serde_json::json!({
                    "model": model,
                    "max_output_tokens": max_tokens,
                    "input": "hi",
                }))?,
            ),
            ApiFormat::Gemini => {
                let base = self.base_url.trim().trim_end_matches('/');
                let url =
                    if base.contains("streamGenerateContent") || base.contains("generateContent") {
                        base.to_string()
                    } else if base.ends_with("/v1")
                        || base.ends_with("/v1beta")
                        || base.contains("/v1/")
                        || base.contains("/v1beta/")
                    {
                        format!("{}/models/{}:generateContent", base, model)
                    } else {
                        format!("{}/v1/models/{}:generateContent", base, model)
                    };
                (
                    url,
                    serde_json::to_string(&serde_json::json!({
                        "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                        "generationConfig": {"maxOutputTokens": max_tokens},
                    }))?,
                )
            }
        };
        // Reuse the canonical header set (auth per format) via build_request's
        // rules: keep this probe aligned with real request authentication.
        let mut req = self
            .http
            .post(url)
            .header("content-type", "application/json");
        match self.format {
            ApiFormat::Anthropic => {
                req = req.header("anthropic-version", ANTHROPIC_VERSION);
                if let Some(key) = &self.api_key {
                    req = req.header("x-api-key", key);
                }
                if let Some(token) = &self.auth_token {
                    req = req.header("authorization", format!("Bearer {token}"));
                }
            }
            ApiFormat::OpenAI | ApiFormat::Responses => {
                if let Some(key) = &self.api_key {
                    req = req.header("Authorization", format!("Bearer {key}"));
                } else if let Some(token) = &self.auth_token {
                    req = req.header("Authorization", format!("Bearer {token}"));
                }
            }
            ApiFormat::Gemini => {
                if let Some(key) = &self.api_key {
                    req = req.header("x-goog-api-key", key);
                }
            }
        }
        if self.base_url.contains("opencode.ai/zen/go")
            || self.base_url.contains("opencode.ai/inference/go")
        {
            req = req.header("x-opencode-session", "nonoclaw");
        }
        let resp = req
            .body(body)
            .send()
            .await
            .map_err(|e| Error::Network(e.to_string()))?;
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        Ok((status, probe_snippet(&text)))
    }

    async fn send_request(
        &self,
        params: &RequestParams,
    ) -> Result<(reqwest::Response, Option<RawApiLogger>)> {
        let (req, logger) = self.build_request(params)?;
        let resp = req
            .send()
            .await
            .map_err(|e| Error::Network(e.to_string()))?;
        let status = resp.status();
        if status.is_success() {
            Ok((resp, logger))
        } else {
            let code = status.as_u16();
            let text = resp.text().await.unwrap_or_default();
            Err(api_error_from_body(code, &text))
        }
    }

    /// Compatibility entry point. For structured partial-content failures and
    /// cancellation use [`Self::run_turn_with_cancel`].
    pub async fn run_turn(
        &self,
        params: &RequestParams,
        on_event: impl FnMut(&StreamEvent),
    ) -> Result<TurnOutput> {
        self.run_turn_with_cancel(params, on_event, CancellationToken::new())
            .await
            .map_err(StreamFailure::into_core)
    }

    /// Execute one real streaming turn. Retries are limited to failures before
    /// response headers arrive; failures after the first response preserve the
    /// partial output in both the returned [`StreamFailure`] and event stream.
    pub async fn run_turn_with_cancel(
        &self,
        params: &RequestParams,
        mut on_event: impl FnMut(&StreamEvent),
        cancel: CancellationToken,
    ) -> std::result::Result<TurnOutput, StreamFailure> {
        if request_has_cache_control(params) {
            let status = self.capabilities().status(ProviderFeature::PromptCaching);
            if !status.is_supported() {
                on_event(&StreamEvent::CapabilityStatus {
                    feature: ProviderFeature::PromptCaching,
                    status,
                });
            }
        }
        self.validate_capabilities(params)
            .map_err(StreamFailure::before_stream)?;

        let retry = self.retry.clone();
        let response = tokio::select! {
            result = with_retry_notify(
                &retry,
                || self.send_request(params),
                |attempt, delay, error| {
                    on_event(&StreamEvent::RetryScheduled {
                        attempt,
                        delay_ms: delay.as_millis().min(u128::from(u64::MAX)) as u64,
                        error: ProviderError::from_core(error, "start_stream"),
                    });
                },
            ) => result.map_err(|error| StreamFailure::before_stream(
                ProviderError::from_core(&error, "start_stream")
            ))?,
            _ = cancel.cancelled() => {
                return Err(StreamFailure::before_stream(ProviderError::cancelled()));
            }
        };

        let result = match self.format {
            ApiFormat::Anthropic => {
                fold_anthropic_stream(response.0, response.1, &mut on_event, &cancel).await
            }
            ApiFormat::OpenAI => {
                fold_openai_stream(response.0, response.1, &mut on_event, &cancel).await
            }
            ApiFormat::Responses => {
                fold_responses_stream(response.0, response.1, &mut on_event, &cancel).await
            }
            ApiFormat::Gemini => {
                fold_gemini_stream(response.0, response.1, &mut on_event, &cancel).await
            }
        };
        if let Err(failure) = &result {
            on_event(&StreamEvent::StreamError {
                error: failure.error.clone(),
                partial: failure.partial.clone(),
            });
        }
        result
    }
}

fn request_has_cache_control(params: &RequestParams) -> bool {
    params
        .system
        .iter()
        .any(|block| block.cache_control.is_some())
        || params.tools.iter().any(|tool| tool.cache_control.is_some())
        || params.messages.iter().any(message_has_cache_control)
}

fn message_has_cache_control(message: &Message) -> bool {
    match &message.content {
        nonoclaw_core::MessageContent::Text(_) => false,
        nonoclaw_core::MessageContent::Blocks(blocks) => blocks.iter().any(|block| {
            matches!(
                block,
                ContentBlock::Text {
                    cache_control: Some(_),
                    ..
                }
            )
        }),
    }
}

/// Fold an Anthropic SSE response stream into a [`TurnOutput`].
async fn fold_anthropic_stream(
    response: reqwest::Response,
    raw_log: Option<RawApiLogger>,
    on_event: &mut impl FnMut(&StreamEvent),
    cancel: &CancellationToken,
) -> std::result::Result<TurnOutput, StreamFailure> {
    let mut parser = SseParser::new();
    let mut stream = response.bytes_stream();
    let mut state = AnthropicState::default();

    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                return Err(state.failure(ProviderError::cancelled()));
            }
            chunk = stream.next() => chunk,
        };
        let Some(chunk) = chunk else { break };
        let bytes =
            chunk.map_err(|error| state.failure(ProviderError::stream(error.to_string(), true)))?;
        if let Some(log) = &raw_log {
            log.append_frame(&bytes);
        }
        parser.feed_bytes(&bytes);
        while let Some(frame) = parser.next_frame() {
            if let Err(error) = handle_frame(
                &frame,
                &mut state.message_id,
                &mut state.model,
                &mut state.usage,
                &mut state.stop_reason,
                &mut state.blocks,
                on_event,
            ) {
                return Err(state.failure(ProviderError::from_core(&error, "parse_stream")));
            }
        }
    }

    let result = state.finish();
    if let Some(log) = &raw_log {
        let summary = match &result {
            Ok(output) => serde_json::json!({
                "outcome": "ok",
                "message_id": output.message_id,
                "model": output.model,
                "stop_reason": format!("{:?}", output.stop_reason),
                "usage": usage_json_with_base(
                    &output.usage,
                    // Anthropic: input_tokens excludes cache read/write siblings.
                    output.usage.input_tokens
                        + output.usage.cache_read_input_tokens
                        + output.usage.cache_creation_input_tokens,
                ),
            }),
            Err(failure) => serde_json::json!({
                "outcome": "error",
                "error": format!("{:?}", failure.error.code),
            }),
        };
        log.write_summary("anthropic", summary);
    }
    result
}

#[derive(Debug, Default)]
struct AnthropicState {
    message_id: String,
    model: String,
    usage: Usage,
    stop_reason: Option<StopReason>,
    blocks: BTreeMap<usize, BlockBuilder>,
}

impl AnthropicState {
    fn partial(&self) -> TurnOutput {
        TurnOutput {
            message_id: self.message_id.clone(),
            model: self.model.clone(),
            content: self
                .blocks
                .values()
                .map(BlockBuilder::finalize_lossy)
                .collect(),
            stop_reason: self.stop_reason.clone(),
            usage: self.usage,
        }
    }

    fn failure(&self, error: ProviderError) -> StreamFailure {
        StreamFailure {
            error,
            partial: self.partial(),
        }
    }

    // StreamFailure intentionally owns the partial output so callers can resume
    // without a public contract change.
    #[allow(clippy::result_large_err)]
    fn finish(self) -> std::result::Result<TurnOutput, StreamFailure> {
        let partial = self.partial();
        let content = self
            .blocks
            .into_values()
            .filter(|block| !matches!(block, BlockBuilder::Text(text) if text.is_empty()))
            .map(BlockBuilder::finalize)
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| StreamFailure {
                error,
                partial: partial.clone(),
            })?;
        Ok(TurnOutput { content, ..partial })
    }
}

#[derive(Debug)]
enum BlockBuilder {
    Text(String),
    ToolUse {
        id: String,
        name: String,
        input_json: String,
    },
    Thinking {
        thinking: String,
        signature: Option<String>,
    },
}

impl BlockBuilder {
    fn finalize(self) -> std::result::Result<ContentBlock, ProviderError> {
        match self {
            BlockBuilder::Text(text) => Ok(ContentBlock::Text {
                text,
                cache_control: None,
            }),
            BlockBuilder::ToolUse {
                id,
                name,
                input_json,
            } => {
                let input = if input_json.is_empty() {
                    serde_json::json!({})
                } else {
                    serde_json::from_str(&input_json).map_err(|error| {
                        ProviderError::invalid_response(format!(
                            "invalid incremental tool arguments for {name}: {error}"
                        ))
                    })?
                };
                Ok(ContentBlock::ToolUse {
                    id,
                    name,
                    input,
                    cache_control: None,
                })
            }
            BlockBuilder::Thinking {
                thinking,
                signature,
            } => Ok(ContentBlock::Thinking {
                thinking,
                signature,
            }),
        }
    }

    fn finalize_lossy(&self) -> ContentBlock {
        match self {
            BlockBuilder::Text(text) => ContentBlock::Text {
                text: text.clone(),
                cache_control: None,
            },
            BlockBuilder::ToolUse {
                id,
                name,
                input_json,
            } => ContentBlock::ToolUse {
                id: id.clone(),
                name: name.clone(),
                input: serde_json::from_str(input_json)
                    .unwrap_or_else(|_| serde_json::json!({"_partial_json": input_json})),
                cache_control: None,
            },
            BlockBuilder::Thinking {
                thinking,
                signature,
            } => ContentBlock::Thinking {
                thinking: thinking.clone(),
                signature: signature.clone(),
            },
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_frame(
    frame: &crate::sse::SseFrame,
    message_id: &mut String,
    model: &mut String,
    usage: &mut Usage,
    stop_reason: &mut Option<StopReason>,
    blocks: &mut BTreeMap<usize, BlockBuilder>,
    on_event: &mut impl FnMut(&StreamEvent),
) -> Result<()> {
    match frame.event.as_str() {
        "message_start" => {
            #[derive(Deserialize)]
            struct P {
                message: M,
            }
            #[derive(Deserialize)]
            struct M {
                id: String,
                #[serde(default)]
                model: String,
                #[serde(default)]
                usage: UsagePart,
            }
            if let Ok(p) = serde_json::from_str::<P>(&frame.data) {
                *message_id = p.message.id.clone();
                *model = p.message.model.clone();
                usage.update_from_part(&p.message.usage);
                on_event(&StreamEvent::MessageStart {
                    message_id: p.message.id,
                    model: p.message.model,
                    usage: p.message.usage,
                });
            }
        }
        "content_block_start" => {
            #[derive(Deserialize)]
            struct P {
                index: usize,
                content_block: B,
            }
            #[derive(Deserialize)]
            struct B {
                #[serde(rename = "type")]
                kind: String,
                #[serde(default)]
                id: Option<String>,
                #[serde(default)]
                name: Option<String>,
                #[serde(default)]
                text: Option<String>,
                #[serde(default)]
                thinking: Option<String>,
            }
            if let Ok(p) = serde_json::from_str::<P>(&frame.data) {
                let b = match p.content_block.kind.as_str() {
                    "tool_use" => BlockBuilder::ToolUse {
                        id: p.content_block.id.unwrap_or_default(),
                        name: p.content_block.name.unwrap_or_default(),
                        input_json: String::new(),
                    },
                    "thinking" | "redacted_thinking" => BlockBuilder::Thinking {
                        thinking: p.content_block.thinking.unwrap_or_default(),
                        signature: None,
                    },
                    _ => BlockBuilder::Text(p.content_block.text.unwrap_or_default()),
                };
                if let BlockBuilder::ToolUse { id, name, .. } = &b {
                    on_event(&StreamEvent::ToolUseStart {
                        index: p.index,
                        id: id.clone(),
                        name: name.clone(),
                    });
                }
                blocks.insert(p.index, b);
            }
        }
        "content_block_delta" => {
            #[derive(Deserialize)]
            struct P {
                index: usize,
                delta: D,
            }
            #[derive(Deserialize)]
            struct D {
                #[serde(rename = "type")]
                kind: String,
                #[serde(default)]
                text: Option<String>,
                #[serde(default)]
                partial_json: Option<String>,
                #[serde(default)]
                thinking: Option<String>,
                #[serde(default)]
                signature: Option<String>,
            }
            if let Ok(p) = serde_json::from_str::<P>(&frame.data) {
                match p.delta.kind.as_str() {
                    "text_delta" => {
                        if let Some(t) = p.delta.text {
                            on_event(&StreamEvent::TextDelta { text: t.clone() });
                            if let Some(BlockBuilder::Text(s)) = blocks.get_mut(&p.index) {
                                s.push_str(&t);
                            }
                        }
                    }
                    "input_json_delta" => {
                        if let Some(pj) = p.delta.partial_json {
                            on_event(&StreamEvent::ToolUseInputDelta {
                                index: p.index,
                                partial_json: pj.clone(),
                            });
                            if let Some(BlockBuilder::ToolUse { input_json, .. }) =
                                blocks.get_mut(&p.index)
                            {
                                input_json.push_str(&pj);
                            }
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = p.delta.thinking {
                            on_event(&StreamEvent::ThinkingDelta {
                                thinking: t.clone(),
                            });
                            if let Some(BlockBuilder::Thinking { thinking, .. }) =
                                blocks.get_mut(&p.index)
                            {
                                thinking.push_str(&t);
                            }
                        }
                    }
                    "signature_delta" => {
                        if let Some(sig) = p.delta.signature {
                            if let Some(BlockBuilder::Thinking { signature, .. }) =
                                blocks.get_mut(&p.index)
                            {
                                *signature = Some(sig);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        "content_block_stop" => {
            #[derive(Deserialize)]
            struct P {
                index: usize,
            }
            if let Ok(p) = serde_json::from_str::<P>(&frame.data) {
                if matches!(blocks.get(&p.index), Some(BlockBuilder::Thinking { .. })) {
                    on_event(&StreamEvent::ThinkingEnd);
                }
                on_event(&StreamEvent::BlockStop { index: p.index });
            }
        }
        "message_delta" => {
            #[derive(Deserialize)]
            struct P {
                delta: D,
                #[serde(default)]
                usage: Option<UsagePart>,
            }
            #[derive(Deserialize)]
            struct D {
                #[serde(default)]
                stop_reason: Option<StopReason>,
            }
            if let Ok(p) = serde_json::from_str::<P>(&frame.data) {
                if let Some(u) = &p.usage {
                    usage.update_from_part(u);
                }
                if p.delta.stop_reason.is_some() {
                    *stop_reason = p.delta.stop_reason.clone();
                }
                on_event(&StreamEvent::MessageDelta {
                    stop_reason: p.delta.stop_reason,
                    usage: p.usage.unwrap_or_default(),
                });
            }
        }
        "message_stop" => {
            on_event(&StreamEvent::MessageStop);
        }
        "error" => {
            return Err(api_error_from_body(0, &frame.data));
        }
        _ => {}
    }
    Ok(())
}

/// Build the streaming request body JSON.
/// Anthropic caps prompt-cache breakpoints at 4 per request (5 for some
/// beta tiers); exceeding the cap is a hard 400. The engine emits system
/// breakpoints (Block 1, project context, memory), a tool-list breakpoint,
/// and a rolling message breakpoint — that can reach 5. Enforce the cap at
/// serialization time.
///
/// The provider builds its cache prefix in the order **tools → system →
/// messages**, so the tool-list breakpoint (end of tools) is fully subsumed
/// by ANY system breakpoint — it is the most redundant marker and the first
/// to drop. When more cuts are needed, drop progressively deeper-into-system
/// markers (Block 1 first); the rolling message breakpoint and the deepest
/// surviving system marker are always kept last.
const MAX_CACHE_BREAKPOINTS: usize = 4;

fn enforce_cache_breakpoint_cap(body: &mut serde_json::Value) {
    // Count breakpoints across the whole payload (tools, system, messages).
    let count_breakpoints = |body: &serde_json::Value| -> usize {
        let arrays = [
            body["tools"].as_array(),
            body["system"].as_array(),
            body["messages"].as_array(),
        ];
        arrays
            .into_iter()
            .flatten()
            .flat_map(|items| {
                items.iter().map(|item| {
                    let own = item.get("cache_control").is_some() as usize;
                    let blocks = item
                        .get("content")
                        .and_then(|content| content.as_array())
                        .map(|blocks| {
                            blocks
                                .iter()
                                .filter(|block| block.get("cache_control").is_some())
                                .count()
                        })
                        .unwrap_or(0);
                    own + blocks
                })
            })
            .sum()
    };
    let total = count_breakpoints(body);
    let mut to_drop = total.saturating_sub(MAX_CACHE_BREAKPOINTS);
    if to_drop == 0 {
        return;
    }
    // Drop oldest-first in prefix order: tools, then system front-to-back,
    // then message blocks oldest-first. The rolling (last-message)
    // breakpoint is the deepest and is kept.
    let mut drop_next = |value: &mut serde_json::Value| -> bool {
        if to_drop == 0 {
            return false;
        }
        value.as_object_mut().map(|map| map.remove("cache_control"));
        to_drop -= 1;
        true
    };
    if let Some(tools) = body["tools"].as_array_mut() {
        for tool in tools.iter_mut() {
            if tool.get("cache_control").is_some() && !drop_next(tool) {
                return;
            }
        }
    }
    if let Some(system) = body["system"].as_array_mut() {
        for block in system.iter_mut() {
            if block.get("cache_control").is_some() && !drop_next(block) {
                return;
            }
        }
    }
    if let Some(messages) = body["messages"].as_array_mut() {
        for message in messages.iter_mut() {
            if let Some(blocks) = message["content"].as_array_mut() {
                for block in blocks.iter_mut() {
                    if block.get("cache_control").is_some() && !drop_next(block) {
                        return;
                    }
                }
            }
        }
    }
}

fn serialize_body_anthropic(params: &RequestParams) -> Result<String> {
    let mut messages_value = serde_json::to_value(&params.messages)?;
    // Session-transcript metadata (`ts`) must never reach the provider: it
    // would 400 on strict schemas and shift prompt-cache bytes every turn.
    if let serde_json::Value::Array(ref mut arr) = messages_value {
        for message in arr.iter_mut() {
            let serde_json::Value::Object(ref mut map) = message else {
                continue;
            };
            map.remove("ts");
            // Empty text blocks 400 on strict Anthropic-compatible endpoints
            // ("text content is empty"). They originate from tool-call-only
            // assistant turns (OpenAI shape) or SSE streams whose
            // content_block_start never received a text_delta. Drop them so
            // sessions recorded before the stream fix replay cleanly.
            if let Some(serde_json::Value::Array(ref mut blocks)) = map.get_mut("content") {
                blocks.retain(|block| {
                    !(block.get("type").and_then(|t| t.as_str()) == Some("text")
                        && block
                            .get("text")
                            .and_then(|t| t.as_str())
                            .unwrap_or("x")
                            .is_empty())
                });
            }
        }
    }
    let mut body = serde_json::json!({
        "model": params.model,
        "max_tokens": params.max_tokens,
        "stream": true,
        "messages": messages_value,
    });
    if !params.system.is_empty() {
        body["system"] = serde_json::to_value(&params.system)?;
    }
    if !params.tools.is_empty() {
        body["tools"] = serde_json::to_value(&params.tools)?;
    }
    enforce_cache_breakpoint_cap(&mut body);
    if let Some(tc) = &params.tool_choice {
        body["tool_choice"] = serde_json::to_value(tc)?;
    }
    if let Some(thinking) = &params.thinking {
        body["thinking"] = serde_json::to_value(thinking)?;
    }
    if let Some(effort) = &params.reasoning_effort {
        body["output_config"] = serde_json::json!({ "effort": effort });
    }
    if let Some(t) = params.temperature {
        body["temperature"] = t.into();
    }
    Ok(serde_json::to_string(&body)?)
}

fn role_str(role: nonoclaw_core::Role) -> &'static str {
    match role {
        nonoclaw_core::Role::User => "user",
        nonoclaw_core::Role::Assistant => "assistant",
    }
}

/// Serialize in OpenAI Chat Completions format.
/// Converts Anthropic-style content blocks to OpenAI format on the fly.
fn serialize_body_openai(params: &RequestParams) -> Result<String> {
    use nonoclaw_core::ContentBlock;
    use nonoclaw_core::MessageContent;

    // Convert messages: Anthropic → OpenAI format
    let mut messages: Vec<serde_json::Value> = Vec::new();

    // System prompt becomes a system message.
    for block in &params.system {
        messages.push(serde_json::json!({
            "role": "system",
            "content": block.text,
        }));
    }

    // Convert each message — process entire Messages, not individual blocks.
    for msg in &params.messages {
        match &msg.content {
            MessageContent::Text(s) => {
                let role = role_str(msg.role);
                messages.push(serde_json::json!({"role": role, "content": s}));
            }
            MessageContent::Blocks(blocks) => {
                // Separate blocks by kind: Text/Image vs ToolUse vs ToolResult
                let mut text_parts: Vec<serde_json::Value> = Vec::new();
                let mut tool_calls: Vec<serde_json::Value> = Vec::new();
                let mut tool_results: Vec<serde_json::Value> = Vec::new();

                for b in blocks {
                    match b {
                        ContentBlock::Text { text, .. } => {
                            text_parts.push(serde_json::json!({"type":"text","text":text}));
                        }
                        ContentBlock::Image { source } => {
                            text_parts.push(serde_json::json!({
                                "type":"image_url",
                                "image_url":{"url": format!("data:{};base64,{}", source.media_type, source.data)}
                            }));
                        }
                        ContentBlock::ToolUse {
                            id, name, input, ..
                        } => {
                            tool_calls.push(serde_json::json!({
                                "id": id, "type": "function",
                                "function": {"name": name, "arguments": serde_json::to_string(input).unwrap_or_default()}
                            }));
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => {
                            let text = match content {
                                nonoclaw_core::ToolResultContent::Text(s) => s.clone(),
                                _ => String::new(),
                            };
                            tool_results.push(serde_json::json!({
                                "role":"tool", "tool_call_id": tool_use_id, "content": text
                            }));
                        }
                        ContentBlock::Thinking { .. } => {}
                    }
                }

                // Combine text parts: single text → plain string;
                // multiple parts (text + image) → content array.
                let content_val = if text_parts.is_empty() {
                    None
                } else if text_parts.len() == 1 && text_parts[0].get("text").is_some() {
                    // Plain text → send as string, not {"type":"text","text":"..."}
                    text_parts[0]["text"].as_str().map(|s| serde_json::json!(s))
                } else {
                    Some(serde_json::json!(text_parts))
                };

                match msg.role {
                    nonoclaw_core::Role::User => {
                        for tr in &tool_results {
                            messages.push(tr.clone());
                        }
                        if let Some(c) = content_val {
                            messages.push(serde_json::json!({"role":"user","content":c}));
                        }
                    }
                    nonoclaw_core::Role::Assistant => {
                        if !tool_calls.is_empty() {
                            let mut m =
                                serde_json::json!({"role":"assistant","tool_calls":tool_calls});
                            if let Some(c) = &content_val {
                                m["content"] = c.clone();
                            }
                            messages.push(m);
                        } else if let Some(c) = content_val {
                            messages.push(serde_json::json!({"role":"assistant","content":c}));
                        }
                    }
                }
            }
        }
    }

    // Convert tool definitions to OpenAI format.
    let tools: Vec<serde_json::Value> = params
        .tools
        .iter()
        .map(|t| {
            serde_json::json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                }
            })
        })
        .collect();

    let mut body = serde_json::json!({
        "model": params.model,
        "max_tokens": params.max_tokens,
        "stream": true,
        "stream_options": {"include_usage": true},
        "messages": messages,
    });
    if !tools.is_empty() {
        body["tools"] = serde_json::json!(tools);
        body["tool_choice"] = match params.tool_choice.as_ref() {
            None | Some(ToolChoice::Auto) => serde_json::json!("auto"),
            Some(ToolChoice::Any) => serde_json::json!("required"),
            Some(ToolChoice::Tool { name }) => serde_json::json!({
                "type": "function",
                "function": {"name": name}
            }),
            Some(ToolChoice::None) => serde_json::json!("none"),
        };
    }
    if let Some(t) = params.temperature {
        body["temperature"] = serde_json::json!(t);
    }
    if let Some(effort) = &params.reasoning_effort {
        // OpenAI Chat Completions dialect (also DeepSeek / GLM / Kimi / Qwen
        // OpenAI-compatible endpoints): top-level `reasoning_effort`.
        body["reasoning_effort"] = serde_json::json!(effort);
    }
    if let Some(extra) = &params.extra_body {
        if let Some(extra_map) = extra.as_object() {
            for (key, value) in extra_map {
                body[key] = value.clone();
            }
        }
    }

    Ok(serde_json::to_string(&body)?)
}

/// OpenAI usage fields use different names than Anthropic.
#[derive(Debug, Clone, Default, Deserialize)]
struct OpenAiUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    prompt_tokens_details: OpenAiPromptTokenDetails,
    /// DeepSeek "Context Caching on Disk" convention: tokens served from its
    /// automatic context cache. Reported at the `usage` level (a sibling of
    /// `prompt_tokens_details`), NOT nested inside it.
    #[serde(default, rename = "prompt_cache_hit_tokens")]
    prompt_cache_hit_tokens: u64,
    /// DeepSeek convention: tokens that missed the cache (billed at full rate).
    /// Kept for provider-diagnostic insight; not part of cache-read accounting.
    #[serde(default, rename = "prompt_cache_miss_tokens")]
    #[allow(dead_code)]
    prompt_cache_miss_tokens: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct OpenAiPromptTokenDetails {
    /// OpenAI / vLLM convention: tokens served from a provider-side cache.
    #[serde(default)]
    cached_tokens: u64,
}

impl OpenAiUsage {
    /// Tokens read from any provider-side cache, across the field-name
    /// dialects (`cached_tokens` / DeepSeek `prompt_cache_hit_tokens`). The
    /// miss counter is kept for budget insight; it is not part of cache reads.
    fn cache_read_tokens(&self) -> u64 {
        self.prompt_tokens_details
            .cached_tokens
            .max(self.prompt_cache_hit_tokens)
    }
}

#[derive(Debug, Default)]
struct OpenAiToolBuilder {
    id: String,
    name: String,
    arguments: String,
    start_emitted: bool,
}

#[derive(Debug, Default)]
struct OpenAiState {
    message_id: String,
    model: String,
    text: String,
    tools: BTreeMap<usize, OpenAiToolBuilder>,
    usage: Usage,
    stop_reason: Option<StopReason>,
    message_started: bool,
    /// Whether a reasoning (`reasoning_content`) block is currently streaming.
    /// When the first visible `content` delta arrives, reasoning has ended and
    /// a `ThinkingEnd` is emitted to time thinking separately from text.
    thinking_active: bool,
}

impl OpenAiState {
    fn partial(&self) -> TurnOutput {
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(ContentBlock::Text {
                text: self.text.clone(),
                cache_control: None,
            });
        }
        content.extend(self.tools.values().map(|tool| {
            ContentBlock::ToolUse {
                id: tool.id.clone(),
                name: tool.name.clone(),
                input: serde_json::from_str(&tool.arguments)
                    .unwrap_or_else(|_| serde_json::json!({"_partial_json": tool.arguments})),
                cache_control: None,
            }
        }));
        TurnOutput {
            message_id: self.message_id.clone(),
            model: self.model.clone(),
            content,
            stop_reason: self.stop_reason.clone(),
            usage: self.usage,
        }
    }

    fn failure(&self, error: ProviderError) -> StreamFailure {
        StreamFailure {
            error,
            partial: self.partial(),
        }
    }

    // StreamFailure intentionally owns the partial output so callers can resume
    // without a public contract change.
    #[allow(clippy::result_large_err)]
    fn finish(self) -> std::result::Result<TurnOutput, StreamFailure> {
        let partial = self.partial();
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(ContentBlock::Text {
                text: self.text,
                cache_control: None,
            });
        }
        for tool in self.tools.into_values() {
            let input = if tool.arguments.is_empty() {
                serde_json::json!({})
            } else {
                // A truncated stream can leave partial JSON arguments. Degrade
                // to a `_partial_json` passthrough (matching `partial()`)
                // instead of failing the whole turn.
                serde_json::from_str(&tool.arguments)
                    .unwrap_or_else(|_| serde_json::json!({"_partial_json": tool.arguments}))
            };
            content.push(ContentBlock::ToolUse {
                id: tool.id,
                name: tool.name,
                input,
                cache_control: None,
            });
        }
        Ok(TurnOutput { content, ..partial })
    }
}

async fn fold_openai_stream(
    response: reqwest::Response,
    raw_log: Option<RawApiLogger>,
    on_event: &mut impl FnMut(&StreamEvent),
    cancel: &CancellationToken,
) -> std::result::Result<TurnOutput, StreamFailure> {
    let mut parser = SseParser::new();
    let mut stream = response.bytes_stream();
    let mut state = OpenAiState::default();
    // `data: [DONE]` is the OpenAI SSE terminal sentinel. Stop reading as soon
    // as we see it instead of waiting for the connection to close — many
    // OpenAI-compatible proxies (e.g. keep-alive gateways) leave the socket
    // open after `[DONE]`, which would otherwise hang the turn until timeout.
    let mut done = false;

    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(state.failure(ProviderError::cancelled())),
            chunk = stream.next() => chunk,
        };
        let Some(chunk) = chunk else { break };
        let bytes =
            chunk.map_err(|error| state.failure(ProviderError::stream(error.to_string(), true)))?;
        if let Some(log) = &raw_log {
            log.append_frame(&bytes);
        }
        parser.feed_bytes(&bytes);
        while let Some(frame) = parser.next_frame() {
            if frame.data.trim() == "[DONE]" {
                on_event(&StreamEvent::MessageStop);
                done = true;
                break;
            }
            let value: serde_json::Value = serde_json::from_str(&frame.data).map_err(|error| {
                state.failure(ProviderError::invalid_response(format!(
                    "invalid OpenAI SSE JSON: {error}"
                )))
            })?;
            if value.get("error").is_some() {
                let error = api_error_from_body(0, &frame.data);
                return Err(state.failure(ProviderError::from_core(&error, "read_stream")));
            }
            handle_openai_chunk(&value, &mut state, on_event)?;
        }
        if done {
            break;
        }
    }

    let result = state.finish();
    if let Some(log) = &raw_log {
        let summary = match &result {
            Ok(output) => serde_json::json!({
                "outcome": "ok",
                "message_id": output.message_id,
                "model": output.model,
                "stop_reason": format!("{:?}", output.stop_reason),
                "usage": usage_json_with_base(
                    &output.usage,
                    // OpenAI/DeepSeek: prompt_tokens already includes cached tokens.
                    output.usage.input_tokens,
                ),
            }),
            Err(failure) => serde_json::json!({
                "outcome": "error",
                "error": format!("{:?}", failure.error.code),
            }),
        };
        log.write_summary("openai", summary);
    }
    result
}

#[allow(clippy::result_large_err)]
fn handle_openai_chunk(
    value: &serde_json::Value,
    state: &mut OpenAiState,
    on_event: &mut impl FnMut(&StreamEvent),
) -> std::result::Result<(), StreamFailure> {
    if let Some(id) = value.get("id").and_then(|value| value.as_str()) {
        state.message_id = id.to_string();
    }
    if let Some(model) = value.get("model").and_then(|value| value.as_str()) {
        state.model = model.to_string();
    }
    if !state.message_started {
        state.message_started = true;
        on_event(&StreamEvent::MessageStart {
            message_id: state.message_id.clone(),
            model: state.model.clone(),
            usage: UsagePart::default(),
        });
    }

    if let Some(raw_usage) = value.get("usage").filter(|usage| !usage.is_null()) {
        let usage = serde_json::from_value::<OpenAiUsage>(raw_usage.clone()).map_err(|error| {
            state.failure(ProviderError::invalid_response(format!(
                "invalid OpenAI usage: {error}"
            )))
        })?;
        let part = UsagePart {
            input_tokens: Some(usage.prompt_tokens),
            output_tokens: Some(usage.completion_tokens),
            // OpenAI-style providers cache automatically: the uncached share
            // of the prompt is what entered the cache this turn, which maps
            // to Anthropic's cache_creation semantics for the UI bars.
            cache_creation_input_tokens: Some(
                usage
                    .prompt_tokens
                    .saturating_sub(usage.cache_read_tokens()),
            ),
            cache_read_input_tokens: Some(usage.cache_read_tokens()),
        };
        state.usage.update_from_part(&part);
        on_event(&StreamEvent::MessageDelta {
            stop_reason: None,
            usage: part,
        });
    }

    let Some(choices) = value.get("choices").and_then(|value| value.as_array()) else {
        return Ok(());
    };
    for choice in choices {
        if let Some(reason) = choice.get("finish_reason").and_then(|value| value.as_str()) {
            // opencode zen (x-preview-f/ox-alpha) signals upstream network failure
            // as a well-formed SSE frame with finish_reason "network_error" instead
            // of an HTTP error or dropped connection. Mapping it to StopReason::Other
            // would make the engine treat the turn as *normally* finished with an
            // empty response (no retry), silently discarding the whole run.
            if reason == "network_error" {
                return Err(StreamFailure {
                    error: ProviderError::stream(
                        format!(
                            "provider stream ended with finish_reason=network_error (model={})",
                            state.model
                        ),
                        true,
                    ),
                    partial: state.partial(),
                });
            }
            let reason = openai_stop_reason(reason);
            state.stop_reason = Some(reason.clone());
            on_event(&StreamEvent::MessageDelta {
                stop_reason: Some(reason),
                usage: UsagePart::default(),
            });
        }
        let delta = &choice["delta"];
        // DeepSeek-style reasoning stream: thinking models (e.g. DeepSeek R1,
        // Zen's ox-alpha/x-preview-f) emit `delta.reasoning_content` before the
        // visible `content`. Surface it as ThinkingDelta so the UI shows the
        // thought process and the turn doesn't look stalled.
        if let Some(thinking) = delta
            .get("reasoning_content")
            .and_then(|value| value.as_str())
        {
            if !thinking.is_empty() {
                state.thinking_active = true;
                on_event(&StreamEvent::ThinkingDelta {
                    thinking: thinking.to_string(),
                });
            }
        }
        if let Some(text) = delta.get("content").and_then(|value| value.as_str()) {
            if !text.is_empty() {
                // First visible text after reasoning: the thinking block just
                // closed. Emit its precise end before streaming the text.
                if state.thinking_active {
                    state.thinking_active = false;
                    on_event(&StreamEvent::ThinkingEnd);
                }
                state.text.push_str(text);
                on_event(&StreamEvent::TextDelta {
                    text: text.to_string(),
                });
            }
        }
        if let Some(tool_calls) = delta.get("tool_calls").and_then(|value| value.as_array()) {
            for tool_call in tool_calls {
                let index = tool_call
                    .get("index")
                    .and_then(|value| value.as_u64())
                    .unwrap_or_default() as usize;
                let tool = state.tools.entry(index).or_default();
                if let Some(id) = tool_call.get("id").and_then(|value| value.as_str()) {
                    tool.id.push_str(id);
                }
                if let Some(name) = tool_call
                    .pointer("/function/name")
                    .and_then(|value| value.as_str())
                {
                    tool.name.push_str(name);
                }
                if !tool.start_emitted && (!tool.id.is_empty() || !tool.name.is_empty()) {
                    tool.start_emitted = true;
                    on_event(&StreamEvent::ToolUseStart {
                        index,
                        id: tool.id.clone(),
                        name: tool.name.clone(),
                    });
                }
                if let Some(arguments) = tool_call
                    .pointer("/function/arguments")
                    .and_then(|value| value.as_str())
                {
                    tool.arguments.push_str(arguments);
                    on_event(&StreamEvent::ToolUseInputDelta {
                        index,
                        partial_json: arguments.to_string(),
                    });
                }
            }
        }
    }
    Ok(())
}

fn openai_stop_reason(reason: &str) -> StopReason {
    match reason {
        "stop" | "end_turn" => StopReason::EndTurn,
        "length" | "max_tokens" => StopReason::MaxTokens,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "content_filter" => StopReason::Refusal,
        other => StopReason::Other(other.to_string()),
    }
}

// ── OpenAI Responses API (`/v1/responses`) ──────────────────────────────────

fn responses_stop_reason(reason: &str) -> StopReason {
    match reason {
        "max_output_tokens" | "length" => StopReason::MaxTokens,
        "tool_use" | "function_call" => StopReason::ToolUse,
        "content_filter" => StopReason::Refusal,
        _ => StopReason::EndTurn,
    }
}

/// Serialize a request for the OpenAI Responses API (used by Zen for
/// GPT / Grok / Muse families). Multimodal input uses `input_image` items.
fn serialize_body_responses(params: &RequestParams) -> Result<String> {
    use nonoclaw_core::ContentBlock;
    use nonoclaw_core::MessageContent;

    let mut input: Vec<serde_json::Value> = Vec::new();
    for message in &params.messages {
        let role = if message.role == nonoclaw_core::Role::Assistant {
            "assistant"
        } else {
            "user"
        };
        match &message.content {
            MessageContent::Text(text) => {
                input.push(serde_json::json!({
                    "role": role,
                    "content": [{"type": if role == "assistant" { "output_text" } else { "input_text" }, "text": text}],
                }));
            }
            MessageContent::Blocks(blocks) => {
                let mut parts: Vec<serde_json::Value> = Vec::new();
                for block in blocks {
                    match block {
                        ContentBlock::Text { text, .. } => {
                            parts.push(serde_json::json!({
                                "type": if role == "assistant" { "output_text" } else { "input_text" },
                                "text": text,
                            }));
                        }
                        ContentBlock::Image { source } => {
                            parts.push(serde_json::json!({
                                "type": "input_image",
                                "image_url": format!("data:{};base64,{}", source.media_type, source.data),
                            }));
                        }
                        ContentBlock::ToolUse {
                            id,
                            name,
                            input: tool_input,
                            ..
                        } => {
                            let call_args = tool_input.to_string();
                            input.push(serde_json::json!({
                                "type": "function_call",
                                "call_id": id,
                                "name": name,
                                "arguments": call_args,
                            }));
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => {
                            let output = match content {
                                nonoclaw_core::ToolResultContent::Text(text) => text.clone(),
                                nonoclaw_core::ToolResultContent::Blocks(blocks) => {
                                    let mut text = String::new();
                                    for block in blocks {
                                        if let ContentBlock::Text { text: t, .. } = block {
                                            text.push_str(t);
                                        }
                                    }
                                    text
                                }
                            };
                            input.push(serde_json::json!({
                                "type": "function_call_output",
                                "call_id": tool_use_id,
                                "output": output,
                            }));
                        }
                        ContentBlock::Thinking { .. } => {
                            // Reasoning blocks are provider-managed in the
                            // Responses API; replaying them is not supported.
                        }
                    }
                }
                if !parts.is_empty() {
                    input.push(serde_json::json!({"role": role, "content": parts}));
                }
            }
        }
    }

    let tools: Vec<serde_json::Value> = params
        .tools
        .iter()
        .map(|t| {
            serde_json::json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.input_schema,
            })
        })
        .collect();

    let system_text: String = params
        .system
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");

    let mut body = serde_json::json!({
        "model": params.model,
        "max_output_tokens": params.max_tokens,
        "stream": true,
        "input": input,
    });
    if !system_text.is_empty() {
        body["instructions"] = serde_json::json!(system_text);
    }
    if !tools.is_empty() {
        body["tools"] = serde_json::json!(tools);
        body["tool_choice"] = match params.tool_choice.as_ref() {
            None | Some(ToolChoice::Auto) => serde_json::json!("auto"),
            Some(ToolChoice::Any) => serde_json::json!("required"),
            Some(ToolChoice::Tool { name }) => {
                serde_json::json!({"type": "function", "name": name})
            }
            Some(ToolChoice::None) => serde_json::json!("none"),
        };
    }
    if let Some(thinking) = &params.thinking {
        // Map thinking config onto the Responses `reasoning.effort` dial.
        let effort = match thinking {
            ThinkingConfig::Enabled { budget_tokens } => {
                if *budget_tokens >= 8000 {
                    "high"
                } else {
                    "medium"
                }
            }
            ThinkingConfig::Adaptive { .. } => "medium",
        };
        body["reasoning"] = serde_json::json!({"effort": effort});
    }
    if let Some(effort) = &params.reasoning_effort {
        // Explicit user choice wins over the budget-derived mapping above.
        body["reasoning"] = serde_json::json!({"effort": effort});
    }
    if let Some(t) = params.temperature {
        body["temperature"] = serde_json::json!(t);
    }
    if let Some(extra) = &params.extra_body {
        if let Some(extra_map) = extra.as_object() {
            for (key, value) in extra_map {
                body[key] = value.clone();
            }
        }
    }
    Ok(serde_json::to_string(&body)?)
}

#[derive(Debug, Default)]
struct ResponsesState {
    message_id: String,
    model: String,
    text: String,
    tools: BTreeMap<usize, OpenAiToolBuilder>,
    usage: Usage,
    stop_reason: Option<StopReason>,
    message_started: bool,
}

impl ResponsesState {
    fn partial(&self) -> TurnOutput {
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(ContentBlock::Text {
                text: self.text.clone(),
                cache_control: None,
            });
        }
        content.extend(self.tools.values().map(|tool| {
            ContentBlock::ToolUse {
                id: tool.id.clone(),
                name: tool.name.clone(),
                input: serde_json::from_str(&tool.arguments)
                    .unwrap_or_else(|_| serde_json::json!({"_partial_json": tool.arguments})),
                cache_control: None,
            }
        }));
        TurnOutput {
            message_id: self.message_id.clone(),
            model: self.model.clone(),
            content,
            stop_reason: self.stop_reason.clone(),
            usage: self.usage,
        }
    }

    fn failure(&self, error: ProviderError) -> StreamFailure {
        StreamFailure {
            error,
            partial: self.partial(),
        }
    }

    #[allow(clippy::result_large_err)]
    fn finish(self) -> std::result::Result<TurnOutput, StreamFailure> {
        let partial = self.partial();
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(ContentBlock::Text {
                text: self.text,
                cache_control: None,
            });
        }
        for tool in self.tools.into_values() {
            let input = if tool.arguments.is_empty() {
                serde_json::json!({})
            } else {
                // A truncated stream can leave partial JSON arguments. Degrade
                // to a `_partial_json` passthrough (matching `partial()`)
                // instead of failing the whole turn.
                serde_json::from_str(&tool.arguments)
                    .unwrap_or_else(|_| serde_json::json!({"_partial_json": tool.arguments}))
            };
            content.push(ContentBlock::ToolUse {
                id: tool.id,
                name: tool.name,
                input,
                cache_control: None,
            });
        }
        Ok(TurnOutput { content, ..partial })
    }
}

#[allow(clippy::result_large_err)]
fn handle_responses_chunk(
    value: &serde_json::Value,
    state: &mut ResponsesState,
    on_event: &mut impl FnMut(&StreamEvent),
) -> std::result::Result<(), StreamFailure> {
    let event_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match event_type {
        "response.created" | "response.in_progress" => {
            let response = &value["response"];
            if let Some(id) = response.get("id").and_then(|v| v.as_str()) {
                state.message_id = id.to_string();
            }
            if let Some(model) = response.get("model").and_then(|v| v.as_str()) {
                state.model = model.to_string();
            }
            if !state.message_started {
                state.message_started = true;
                on_event(&StreamEvent::MessageStart {
                    message_id: state.message_id.clone(),
                    model: state.model.clone(),
                    usage: UsagePart::default(),
                });
            }
        }
        "response.output_text.delta" => {
            if let Some(delta) = value.get("delta").and_then(|v| v.as_str()) {
                if !delta.is_empty() {
                    state.text.push_str(delta);
                    on_event(&StreamEvent::TextDelta {
                        text: delta.to_string(),
                    });
                }
            }
        }
        "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
            if let Some(delta) = value.get("delta").and_then(|v| v.as_str()) {
                if !delta.is_empty() {
                    on_event(&StreamEvent::ThinkingDelta {
                        thinking: delta.to_string(),
                    });
                }
            }
        }
        "response.output_item.added" => {
            let item = &value["item"];
            if item.get("type").and_then(|v| v.as_str()) == Some("function_call") {
                let index = value
                    .get("output_index")
                    .and_then(|v| v.as_u64())
                    .unwrap_or_default() as usize;
                let tool = state.tools.entry(index).or_default();
                if let Some(id) = item.get("call_id").and_then(|v| v.as_str()) {
                    tool.id.push_str(id);
                }
                if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                    tool.name.push_str(name);
                }
                if !tool.start_emitted && !tool.id.is_empty() {
                    tool.start_emitted = true;
                    on_event(&StreamEvent::ToolUseStart {
                        index,
                        id: tool.id.clone(),
                        name: tool.name.clone(),
                    });
                }
            }
        }
        "response.function_call_arguments.delta" => {
            let index = value
                .get("output_index")
                .and_then(|v| v.as_u64())
                .unwrap_or_default() as usize;
            if let Some(delta) = value.get("delta").and_then(|v| v.as_str()) {
                let tool = state.tools.entry(index).or_default();
                tool.arguments.push_str(delta);
                on_event(&StreamEvent::ToolUseInputDelta {
                    index,
                    partial_json: delta.to_string(),
                });
            }
        }
        "response.completed" | "response.incomplete" | "response.failed" => {
            let response = &value["response"];
            if let Some(usage) = response.get("usage").filter(|u| !u.is_null()) {
                let input_tokens = usage
                    .get("input_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or_default();
                let output_tokens = usage
                    .get("output_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or_default();
                let cached = usage
                    .pointer("/input_tokens_details/cached_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or_default();
                let part = UsagePart {
                    input_tokens: Some(input_tokens),
                    output_tokens: Some(output_tokens),
                    cache_creation_input_tokens: Some(input_tokens.saturating_sub(cached)),
                    cache_read_input_tokens: Some(cached),
                };
                state.usage.update_from_part(&part);
                on_event(&StreamEvent::MessageDelta {
                    stop_reason: None,
                    usage: part,
                });
            }
            let reason = response
                .pointer("/status_details/reason")
                .or_else(|| response.get("status"))
                .and_then(|v| v.as_str())
                .unwrap_or("completed");
            let stop_reason = if event_type == "response.completed"
                && state.tools.values().any(|t| !t.id.is_empty())
            {
                StopReason::ToolUse
            } else {
                responses_stop_reason(reason)
            };
            state.stop_reason = Some(stop_reason.clone());
            on_event(&StreamEvent::MessageDelta {
                stop_reason: Some(stop_reason),
                usage: UsagePart::default(),
            });
            on_event(&StreamEvent::MessageStop);
        }
        _ => {}
    }
    Ok(())
}

async fn fold_responses_stream(
    response: reqwest::Response,
    raw_log: Option<RawApiLogger>,
    on_event: &mut impl FnMut(&StreamEvent),
    cancel: &CancellationToken,
) -> std::result::Result<TurnOutput, StreamFailure> {
    let mut parser = SseParser::new();
    let mut stream = response.bytes_stream();
    let mut state = ResponsesState::default();
    let mut done = false;

    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(state.failure(ProviderError::cancelled())),
            chunk = stream.next() => chunk,
        };
        let Some(chunk) = chunk else { break };
        let bytes =
            chunk.map_err(|error| state.failure(ProviderError::stream(error.to_string(), true)))?;
        if let Some(log) = &raw_log {
            log.append_frame(&bytes);
        }
        parser.feed_bytes(&bytes);
        while let Some(frame) = parser.next_frame() {
            if frame.data.trim() == "[DONE]" {
                on_event(&StreamEvent::MessageStop);
                done = true;
                break;
            }
            let value: serde_json::Value = serde_json::from_str(&frame.data).map_err(|error| {
                state.failure(ProviderError::invalid_response(format!(
                    "invalid Responses SSE JSON: {error}"
                )))
            })?;
            if value.get("error").is_some() {
                let error = api_error_from_body(0, &frame.data);
                return Err(state.failure(ProviderError::from_core(&error, "read_stream")));
            }
            handle_responses_chunk(&value, &mut state, on_event)?;
            if matches!(
                value.get("type").and_then(|v| v.as_str()),
                Some("response.completed") | Some("response.failed") | Some("response.incomplete")
            ) {
                done = true;
                break;
            }
        }
        if done {
            break;
        }
    }

    let result = state.finish();
    if let Some(log) = &raw_log {
        let summary = match &result {
            Ok(output) => serde_json::json!({
                "outcome": "ok",
                "message_id": output.message_id,
                "model": output.model,
                "stop_reason": format!("{:?}", output.stop_reason),
                "usage": usage_json_with_base(&output.usage, output.usage.input_tokens),
            }),
            Err(failure) => serde_json::json!({
                "outcome": "error",
                "error": format!("{:?}", failure.error.code),
            }),
        };
        log.write_summary("responses", summary);
    }
    result
}

// ── Google Gemini native API (`streamGenerateContent`) ──────────────────────

fn gemini_stop_reason(reason: &str) -> StopReason {
    match reason {
        "MAX_TOKENS" => StopReason::MaxTokens,
        "SAFETY" | "PROHIBITED_CONTENT" | "BLOCKLIST" => StopReason::Refusal,
        "STOP" => StopReason::EndTurn,
        other => StopReason::Other(other.to_string()),
    }
}

/// Serialize a request for the Gemini native API. Multimodal input uses
/// `inline_data` parts. Tool results map to `functionResponse` parts keyed by
/// the tool *name* (Gemini matches by name, not id), resolved from preceding
/// assistant `functionCall` blocks.
fn serialize_body_gemini(params: &RequestParams) -> Result<String> {
    use nonoclaw_core::ContentBlock;
    use nonoclaw_core::MessageContent;

    let mut contents: Vec<serde_json::Value> = Vec::new();
    // call_id → function name, resolved from assistant functionCall blocks.
    let mut call_names: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();

    for message in &params.messages {
        let role = if message.role == nonoclaw_core::Role::Assistant {
            "model"
        } else {
            "user"
        };
        match &message.content {
            MessageContent::Text(text) => {
                contents.push(serde_json::json!({"role": role, "parts": [{"text": text}]}));
            }
            MessageContent::Blocks(blocks) => {
                let mut parts: Vec<serde_json::Value> = Vec::new();
                for block in blocks {
                    match block {
                        ContentBlock::Text { text, .. } => {
                            parts.push(serde_json::json!({"text": text}));
                        }
                        ContentBlock::Image { source } => {
                            parts.push(serde_json::json!({
                                "inline_data": {
                                    "mime_type": source.media_type,
                                    "data": source.data,
                                }
                            }));
                        }
                        ContentBlock::ToolUse {
                            id, name, input, ..
                        } => {
                            call_names.insert(id.clone(), name.clone());
                            parts.push(serde_json::json!({
                                "functionCall": {"name": name, "args": input}
                            }));
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                            ..
                        } => {
                            let response = match content {
                                nonoclaw_core::ToolResultContent::Text(text) => {
                                    serde_json::json!({"result": text, "isError": is_error.unwrap_or(false)})
                                }
                                nonoclaw_core::ToolResultContent::Blocks(blocks) => {
                                    let mut text = String::new();
                                    for block in blocks {
                                        if let ContentBlock::Text { text: t, .. } = block {
                                            text.push_str(t);
                                        }
                                    }
                                    serde_json::json!({"result": text, "isError": is_error.unwrap_or(false)})
                                }
                            };
                            let name = call_names.get(tool_use_id).cloned().unwrap_or_else(|| {
                                tool_use_id
                                    .split('_')
                                    .next()
                                    .unwrap_or(tool_use_id)
                                    .to_string()
                            });
                            parts.push(serde_json::json!({
                                "functionResponse": {"name": name, "response": response}
                            }));
                        }
                        ContentBlock::Thinking { .. } => {
                            // Gemini manages its own thought chain server-side.
                        }
                    }
                }
                if !parts.is_empty() {
                    contents.push(serde_json::json!({"role": role, "parts": parts}));
                }
            }
        }
    }

    let mut body = serde_json::json!({
        "model": params.model,
        "contents": contents,
        "generationConfig": {
            "maxOutputTokens": params.max_tokens,
        },
    });
    let system_text: String = params
        .system
        .iter()
        .map(|b| b.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    if !system_text.is_empty() {
        body["systemInstruction"] = serde_json::json!({"parts": [{"text": system_text}]});
    }
    if !params.tools.is_empty() {
        let declarations: Vec<serde_json::Value> = params
            .tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                })
            })
            .collect();
        body["tools"] = serde_json::json!([{"functionDeclarations": declarations}]);
        body["toolConfig"] = serde_json::json!({
            "functionCallingConfig": {"mode": "AUTO"}
        });
    }
    if let Some(t) = params.temperature {
        body["generationConfig"]["temperature"] = serde_json::json!(t);
    }
    if let Some(thinking) = &params.thinking {
        body["generationConfig"]["thinkingConfig"] = serde_json::json!({"includeThoughts": true});
        if let ThinkingConfig::Enabled { budget_tokens } = thinking {
            body["generationConfig"]["thinkingConfig"]["thinkingBudget"] =
                serde_json::json!(budget_tokens);
        }
    }
    if let Some(effort) = &params.reasoning_effort {
        // Gemini takes an upper-case enum `thinkingLevel`; it is mutually
        // exclusive with `thinkingBudget`, so drop the budget when set.
        body["generationConfig"]["thinkingConfig"]["thinkingLevel"] =
            serde_json::json!(effort.to_ascii_uppercase());
        if let Some(cfg) = body["generationConfig"]["thinkingConfig"].as_object_mut() {
            cfg.remove("thinkingBudget");
        }
    }
    if let Some(extra) = &params.extra_body {
        if let Some(extra_map) = extra.as_object() {
            for (key, value) in extra_map {
                body[key] = value.clone();
            }
        }
    }
    Ok(serde_json::to_string(&body)?)
}

#[derive(Debug, Default)]
struct GeminiState {
    message_id: String,
    model: String,
    text: String,
    tools: BTreeMap<usize, OpenAiToolBuilder>,
    tool_call_counter: usize,
    usage: Usage,
    stop_reason: Option<StopReason>,
    message_started: bool,
}

impl GeminiState {
    fn partial(&self) -> TurnOutput {
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(ContentBlock::Text {
                text: self.text.clone(),
                cache_control: None,
            });
        }
        content.extend(self.tools.values().map(|tool| {
            ContentBlock::ToolUse {
                id: tool.id.clone(),
                name: tool.name.clone(),
                input: serde_json::from_str(&tool.arguments)
                    .unwrap_or_else(|_| serde_json::json!({"_partial_json": tool.arguments})),
                cache_control: None,
            }
        }));
        TurnOutput {
            message_id: self.message_id.clone(),
            model: self.model.clone(),
            content,
            stop_reason: self.stop_reason.clone(),
            usage: self.usage,
        }
    }

    fn failure(&self, error: ProviderError) -> StreamFailure {
        StreamFailure {
            error,
            partial: self.partial(),
        }
    }

    #[allow(clippy::result_large_err)]
    fn finish(self) -> std::result::Result<TurnOutput, StreamFailure> {
        let partial = self.partial();
        let mut content = Vec::new();
        if !self.text.is_empty() {
            content.push(ContentBlock::Text {
                text: self.text,
                cache_control: None,
            });
        }
        for tool in self.tools.into_values() {
            // Gemini function calls arrive whole (no incremental deltas), so
            // the stored arguments are the direct JSON serialization.
            let input = if tool.arguments.is_empty() {
                serde_json::json!({})
            } else {
                serde_json::from_str(&tool.arguments)
                    .unwrap_or_else(|_| serde_json::json!({"_gemini_raw": tool.arguments}))
            };
            content.push(ContentBlock::ToolUse {
                id: tool.id,
                name: tool.name,
                input,
                cache_control: None,
            });
        }
        Ok(TurnOutput { content, ..partial })
    }
}

#[allow(clippy::result_large_err)]
fn handle_gemini_chunk(
    value: &serde_json::Value,
    state: &mut GeminiState,
    on_event: &mut impl FnMut(&StreamEvent),
) -> std::result::Result<(), StreamFailure> {
    if !state.message_started {
        state.message_started = true;
        if state.message_id.is_empty() {
            state.message_id = format!("gemini-{}", uuid_timestamp());
        }
        if state.model.is_empty() {
            state.model = value
                .get("modelVersion")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
        }
        on_event(&StreamEvent::MessageStart {
            message_id: state.message_id.clone(),
            model: state.model.clone(),
            usage: UsagePart::default(),
        });
    }
    if let Some(model) = value.get("modelVersion").and_then(|v| v.as_str()) {
        if state.model.is_empty() {
            state.model = model.to_string();
        }
    }

    if let Some(usage) = value.get("usageMetadata").filter(|u| !u.is_null()) {
        let input_tokens = usage
            .get("promptTokenCount")
            .and_then(|v| v.as_u64())
            .unwrap_or_default();
        let output_tokens = usage
            .get("candidatesTokenCount")
            .and_then(|v| v.as_u64())
            .unwrap_or_default();
        let part = UsagePart {
            input_tokens: Some(input_tokens),
            output_tokens: Some(output_tokens),
            cache_creation_input_tokens: Some(input_tokens),
            cache_read_input_tokens: Some(0),
        };
        state.usage.update_from_part(&part);
        on_event(&StreamEvent::MessageDelta {
            stop_reason: None,
            usage: part,
        });
    }

    let Some(candidates) = value.get("candidates").and_then(|v| v.as_array()) else {
        return Ok(());
    };
    for candidate in candidates {
        if let Some(reason) = candidate.get("finishReason").and_then(|v| v.as_str()) {
            let reason = gemini_stop_reason(reason);
            state.stop_reason = Some(reason.clone());
            on_event(&StreamEvent::MessageDelta {
                stop_reason: Some(reason),
                usage: UsagePart::default(),
            });
        }
        let parts = &candidate["content"]["parts"];
        let Some(parts) = parts.as_array() else {
            continue;
        };
        for part in parts {
            if let Some(text) = part.get("text").and_then(|v| v.as_str()) {
                if !text.is_empty() {
                    if part.get("thought").and_then(|v| v.as_bool()) == Some(true) {
                        on_event(&StreamEvent::ThinkingDelta {
                            thinking: text.to_string(),
                        });
                    } else {
                        state.text.push_str(text);
                        on_event(&StreamEvent::TextDelta {
                            text: text.to_string(),
                        });
                    }
                }
            }
            if let Some(call) = part.get("functionCall") {
                let name = call
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown");
                let id = format!("call_{}_{}", uuid_timestamp(), state.tool_call_counter);
                state.tool_call_counter += 1;
                let args = call
                    .get("args")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                let index = state.tools.len();
                let tool = state.tools.entry(index).or_default();
                tool.id = id.clone();
                tool.name = name.to_string();
                tool.arguments = args.to_string();
                tool.start_emitted = true;
                on_event(&StreamEvent::ToolUseStart {
                    index,
                    id,
                    name: name.to_string(),
                });
                on_event(&StreamEvent::ToolUseInputDelta {
                    index,
                    partial_json: args.to_string(),
                });
            }
        }
    }
    Ok(())
}

fn uuid_timestamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default()
}

async fn fold_gemini_stream(
    response: reqwest::Response,
    raw_log: Option<RawApiLogger>,
    on_event: &mut impl FnMut(&StreamEvent),
    cancel: &CancellationToken,
) -> std::result::Result<TurnOutput, StreamFailure> {
    let mut parser = SseParser::new();
    let mut stream = response.bytes_stream();
    let mut state = GeminiState::default();

    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(state.failure(ProviderError::cancelled())),
            chunk = stream.next() => chunk,
        };
        let Some(chunk) = chunk else { break };
        let bytes =
            chunk.map_err(|error| state.failure(ProviderError::stream(error.to_string(), true)))?;
        if let Some(log) = &raw_log {
            log.append_frame(&bytes);
        }
        parser.feed_bytes(&bytes);
        while let Some(frame) = parser.next_frame() {
            let value: serde_json::Value = serde_json::from_str(&frame.data).map_err(|error| {
                state.failure(ProviderError::invalid_response(format!(
                    "invalid Gemini SSE JSON: {error}"
                )))
            })?;
            if let Some(error) = value.get("error") {
                let message = error
                    .pointer("/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Gemini API error");
                let status = error
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("UNKNOWN");
                return Err(state.failure(ProviderError::invalid_response(format!(
                    "{status}: {message}"
                ))));
            }
            handle_gemini_chunk(&value, &mut state, on_event)?;
        }
    }
    on_event(&StreamEvent::MessageStop);

    let result = state.finish();
    if let Some(log) = &raw_log {
        let summary = match &result {
            Ok(output) => serde_json::json!({
                "outcome": "ok",
                "message_id": output.message_id,
                "model": output.model,
                "stop_reason": format!("{:?}", output.stop_reason),
                "usage": usage_json_with_base(&output.usage, output.usage.input_tokens),
            }),
            Err(failure) => serde_json::json!({
                "outcome": "error",
                "error": format!("{:?}", failure.error.code),
            }),
        };
        log.write_summary("gemini", summary);
    }
    result
}

/// Prompt diagnostics are opt-in and contain structure/size metadata only.
/// Raw system text, user messages, tool descriptions, hidden reasoning, and
/// attachment bytes are never written, even when diagnostics are enabled.
fn prompt_log_requested(value: Option<&str>) -> bool {
    value.is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

// ── Raw API traffic logging (opt-in, full fidelity) ─────────────────────────
//
// Unlike the redacted prompt metadata log above, this captures EVERYTHING:
// full request bodies, raw SSE frames, and per-turn usage summaries. It is the
// diagnostic channel for provider quirks (cache-hit accounting dialects,
// unexpected usage field shapes). Strictly opt-in via `--log-raw-api` (which
// sets `NONOCLAW_RAW_API_LOG=1`) because payloads include prompts and keys
// are the only thing excluded (keys live in headers, never logged).

fn raw_api_log_enabled() -> bool {
    std::env::var_os("NONOCLAW_RAW_API_LOG")
        .map(|value| {
            matches!(
                value.to_string_lossy().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(false)
}

fn sanitize_trace_label(trace: &str) -> String {
    trace
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .take(96)
        .collect()
}

/// One logged API attempt: request JSON + raw SSE response + usage summary.
struct RawApiLogger {
    response_path: std::path::PathBuf,
    summary_path: std::path::PathBuf,
}

impl RawApiLogger {
    fn create(params: &RequestParams, url: &str, body: &str, api_format: &str) -> Option<Self> {
        if !raw_api_log_enabled() {
            return None;
        }
        static WARNING: std::sync::Once = std::sync::Once::new();
        WARNING.call_once(|| {
            tracing::warn!(
                "raw API logging enabled — full unredacted request/response payloads are being written to .nonoclaw/logs/api/"
            );
        });
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        let dir = cwd.join(".nonoclaw/logs/api");
        if std::fs::create_dir_all(&dir).is_err() {
            return None;
        }
        // Gate ④ (retention): raw payloads are secrets; prune once per
        // process so old files do not accumulate forever.
        static PRUNE: std::sync::Once = std::sync::Once::new();
        PRUNE.call_once(|| prune_raw_api_logs(&dir));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let trace = sanitize_trace_label(params.trace_label.as_deref().unwrap_or("unknown"));
        let stem = format!("{ms}-{trace}");
        let payload = serde_json::json!({
            "format": "nonoclaw-raw-api-request-v1",
            "api_format": api_format,
            "trace": params.trace_label,
            "model": params.model,
            "url": url,
            "body": serde_json::from_str::<serde_json::Value>(body)
                .unwrap_or(serde_json::Value::String(body.to_string())),
        });
        let request_path = dir.join(format!("{stem}.request.json"));
        let pretty = serde_json::to_string_pretty(&payload).ok()?;
        write_private_file(&request_path, pretty.as_bytes())?;
        Some(Self {
            response_path: dir.join(format!("{stem}.resp.sse")),
            summary_path: dir.join(format!("{stem}.summary.json")),
        })
    }

    /// Append raw SSE bytes exactly as received (diagnostics need fidelity).
    fn append_frame(&self, bytes: &[u8]) {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.response_path)
        {
            let _ = file.write_all(bytes);
        }
    }

    /// Final per-turn accounting, including the folded usage the UI sees.
    fn write_summary(&self, status: &str, summary: serde_json::Value) {
        let payload = serde_json::json!({
            "format": "nonoclaw-raw-api-summary-v1",
            "status": status,
            "summary": summary,
        });
        if let Ok(pretty) = serde_json::to_string_pretty(&payload) {
            let _ = write_private_file(&self.summary_path, pretty.as_bytes());
        }
    }
}

fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> Option<()> {
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).ok()?;
    use std::io::Write;
    file.write_all(bytes).ok()
}

/// Gate ④ (retention): raw API payloads are secrets themselves; sweep files
/// older than the retention window so they do not accumulate indefinitely.
/// Default 7 days, overridable via `NONOCLAW_RAW_API_LOG_RETENTION_DAYS`
/// (0 disables pruning). Runs once per process on the first raw write.
fn prune_raw_api_logs(dir: &std::path::Path) {
    let days: u64 = std::env::var("NONOCLAW_RAW_API_LOG_RETENTION_DAYS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(7);
    if days == 0 {
        return;
    }
    let Some(cutoff) =
        std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(days * 86_400))
    else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        if let Ok(modified) = meta.modified() {
            if modified < cutoff {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// Same as [`usage_json`] but with an explicit input-token base (use the
/// provider-reported total prompt size when the format embeds cached tokens
/// inside it, e.g. OpenAI `prompt_tokens`). Anthropic callers pass
/// `input + cache_read + cache_write`; OpenAI callers pass `input_tokens`
/// alone (`prompt_tokens` already includes cached tokens, so the sum would
/// double-count).
fn usage_json_with_base(usage: &nonoclaw_core::Usage, input_base: u64) -> serde_json::Value {
    let hit_rate = if input_base > 0 {
        Some((usage.cache_read_input_tokens as f64 / input_base as f64) * 100.0)
    } else {
        None
    };
    serde_json::json!({
        "input_tokens": usage.input_tokens,
        "output_tokens": usage.output_tokens,
        "cache_creation_input_tokens": usage.cache_creation_input_tokens,
        "cache_read_input_tokens": usage.cache_read_input_tokens,
        "cache_hit_rate_pct": hit_rate,
    })
}

fn write_prompt_log(params: &RequestParams, _body: &str, _url: &str) {
    let setting = std::env::var("NONOCLAW_PROMPT_LOG").ok();
    if !prompt_log_requested(setting.as_deref()) {
        return;
    }
    static WARNING: std::sync::Once = std::sync::Once::new();
    WARNING.call_once(|| {
        tracing::warn!(
            "NONOCLAW_PROMPT_LOG is enabled; only redacted prompt metadata will be written"
        );
    });

    let trace = params.trace_label.as_deref().unwrap_or("unknown");
    if trace.starts_with("hook-") {
        tracing::debug!(
            trace,
            "hook prompt log omitted (sensitive payload redacted)"
        );
        return;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let log_dir = cwd.join(".nonoclaw/logs/prompts");
    if let Err(error) = std::fs::create_dir_all(&log_dir) {
        tracing::warn!(kind = ?error.kind(), "cannot create prompt log directory");
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(error) =
            std::fs::set_permissions(&log_dir, std::fs::Permissions::from_mode(0o700))
        {
            tracing::warn!(kind = ?error.kind(), "cannot secure prompt log directory");
            return;
        }
    }
    let safe: String = trace
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .take(96)
        .collect();
    let path = log_dir.join(format!("{safe}.json"));
    let pretty = serde_json::to_string_pretty(&redacted_prompt_metadata(params))
        .unwrap_or_else(|_| "{\"error\":\"redacted prompt metadata unavailable\"}".into());

    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(mut file) => {
            use std::io::Write;
            if let Err(error) = file.write_all(pretty.as_bytes()) {
                tracing::warn!(kind = ?error.kind(), "failed to write redacted prompt log");
            }
        }
        Err(error) => tracing::warn!(kind = ?error.kind(), "failed to open redacted prompt log"),
    }
}

fn redacted_prompt_metadata(params: &RequestParams) -> serde_json::Value {
    let messages = params
        .messages
        .iter()
        .map(|message| {
            let (kind, chars, attachments) = match &message.content {
                nonoclaw_core::MessageContent::Text(text) => ("text", text.chars().count(), 0),
                nonoclaw_core::MessageContent::Blocks(blocks) => {
                    let chars = blocks
                        .iter()
                        .map(|block| match block {
                            nonoclaw_core::ContentBlock::Text { text, .. } => text.chars().count(),
                            _ => 0,
                        })
                        .sum();
                    let attachments = blocks
                        .iter()
                        .filter(|block| matches!(block, nonoclaw_core::ContentBlock::Image { .. }))
                        .count();
                    ("blocks", chars, attachments)
                }
            };
            serde_json::json!({
                "role": message.role,
                "content": "[REDACTED PROMPT CONTENT]",
                "content_kind": kind,
                "text_chars": chars,
                "attachment_count": attachments
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "format": "nonoclaw-redacted-prompt-v1",
        "warning": "Prompt content, hidden reasoning, credentials, and attachments are omitted.",
        "trace": params.trace_label,
        "model": params.model,
        "max_tokens": params.max_tokens,
        "system": params.system.iter().map(|block| serde_json::json!({
            "content": "[REDACTED SYSTEM PROMPT]",
            "text_chars": block.text.chars().count(),
            "cached": block.cache_control.is_some()
        })).collect::<Vec<_>>(),
        "messages": messages,
        "tools": params.tools.iter().map(|tool| serde_json::json!({
            "name": tool.name,
            "description": "[REDACTED TOOL PROMPT]"
        })).collect::<Vec<_>>()
    })
}

// ── Prompt dump (structured logging) ────────────────────────────────────────

fn dump_prompt_anthropic(params: &RequestParams, _body: &str) {
    let sep = "═".repeat(72);
    let thin = "─".repeat(72);

    // ── System blocks ──
    let mut sys_chars = 0usize;
    let mut block1 = String::new();
    let mut block2 = String::new();
    for (i, b) in params.system.iter().enumerate() {
        let label = if b.cache_control.is_some() {
            "BLOCK #1  [CACHED · ephemeral]"
        } else {
            "BLOCK #2  [UNCACHED]"
        };
        let chars = b.text.chars().count();
        sys_chars += chars;
        let _preview = b.text.lines().take(8).collect::<Vec<_>>().join("\n");
        if i == 0 {
            block1 = format!("  {label:36} {chars:>6} chars");
        } else {
            block2 = format!("  {label:36} {chars:>6} chars");
        }
    }

    // ── Tools ──
    let tools_chars: usize = params
        .tools
        .iter()
        .map(|t| serde_json::to_string(t).map(|s| s.len()).unwrap_or(0))
        .sum();
    let tool_names: Vec<&str> = params.tools.iter().map(|t| t.name.as_str()).collect();

    // ── Messages ──
    let msg_chars: usize = params
        .messages
        .iter()
        .map(|m| match &m.content {
            nonoclaw_core::MessageContent::Text(s) => s.chars().count(),
            nonoclaw_core::MessageContent::Blocks(bs) => bs
                .iter()
                .map(|b| match b {
                    nonoclaw_core::ContentBlock::Text { text, .. } => text.chars().count(),
                    nonoclaw_core::ContentBlock::Image { .. } => 1200,
                    _ => 200,
                })
                .sum(),
        })
        .sum();
    let est_tokens = (sys_chars + tools_chars + msg_chars) / 4 + params.messages.len() * 4;
    let trace = params.trace_label.as_deref().unwrap_or("?");

    tracing::info!(
        "\n{sep}\n\
         📤  TURN REQUEST  [{trace}]\n\
         {sep}\n\
         Model:     {model}\n\
         Max out:   {max_tok} tokens\n\
         Sessions:  {n_msgs} messages · ~{est} est. tokens\n\
         {thin}\n\
         {b1}\n\
         {b2}\n\
         {thin}\n\
           TOOLS   · {n_tools:>2} total · {t_chars:>6} chars  {t_names}\n\
         {thin}\n\
           MESSAGES · {n_msgs:>2} total · {m_chars:>6} chars\n\
         {thin}\n\
         Message roles: {roles}\n\
         {sep}",
        model = params.model,
        max_tok = params.max_tokens,
        n_msgs = params.messages.len(),
        est = est_tokens,
        b1 = block1,
        b2 = block2,
        n_tools = params.tools.len(),
        t_chars = tools_chars,
        t_names = tool_names.join(", "),
        m_chars = msg_chars,
        roles = params
            .messages
            .iter()
            .map(|m| match m.role {
                nonoclaw_core::Role::User => "U",
                nonoclaw_core::Role::Assistant => "A",
            })
            .collect::<Vec<_>>()
            .join(" "),
    );
}

fn dump_prompt_openai(params: &RequestParams, _body: &str) {
    let sep = "═".repeat(72);
    let thin = "─".repeat(72);

    let sys_chars: usize = params.system.iter().map(|b| b.text.chars().count()).sum();
    // Per-block breakdown for debugging large system prompts.
    let block_sizes: Vec<String> = params
        .system
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let cached = if b.cache_control.is_some() {
                "[CACHED]"
            } else {
                "[UNCACHED]"
            };
            let lines = b.text.lines().count();
            format!(
                "Block#{} {} {}chars {}lines",
                i + 1,
                cached,
                b.text.chars().count(),
                lines
            )
        })
        .collect();

    let msg_chars: usize = params
        .messages
        .iter()
        .map(|m| match &m.content {
            nonoclaw_core::MessageContent::Text(s) => s.chars().count(),
            nonoclaw_core::MessageContent::Blocks(bs) => bs
                .iter()
                .map(|b| match b {
                    nonoclaw_core::ContentBlock::Text { text, .. } => text.chars().count(),
                    nonoclaw_core::ContentBlock::Image { .. } => 1200,
                    _ => 200,
                })
                .sum(),
        })
        .sum();
    let est_tokens = (sys_chars + msg_chars) / 4 + params.messages.len() * 4;

    let img_count: usize = params
        .messages
        .iter()
        .map(|m| match &m.content {
            nonoclaw_core::MessageContent::Blocks(bs) => bs
                .iter()
                .filter(|b| matches!(b, nonoclaw_core::ContentBlock::Image { .. }))
                .count(),
            _ => 0,
        })
        .sum();

    let trace = params.trace_label.as_deref().unwrap_or("?");
    let block_detail = block_sizes.join("\n  ");

    tracing::info!(
        "\n{sep}\n\
         📤  TURN REQUEST  [OpenAI] [{trace}]\n\
         {sep}\n\
         Model:     {model}\n\
         Max out:   {max_tok} tokens\n\
         {thin}\n\
           SYSTEM   · {s_chars:>6} chars ({n_sys} blocks):\n  {blocks}\n\
         {thin}\n\
           MESSAGES · {n_msgs:>2} total · {m_chars:>6} chars · {img} images\n\
         {thin}\n\
         Message roles: {roles}\n\
         ~{est} est. tokens\n\
         {sep}",
        model = params.model,
        max_tok = params.max_tokens,
        s_chars = sys_chars,
        n_sys = params.system.len(),
        blocks = block_detail,
        n_msgs = params.messages.len(),
        m_chars = msg_chars,
        img = img_count,
        est = est_tokens,
        roles = params
            .messages
            .iter()
            .map(|m| match m.role {
                nonoclaw_core::Role::User => "U",
                nonoclaw_core::Role::Assistant => "A",
            })
            .collect::<Vec<_>>()
            .join(" "),
    );
}

/// Translate a non-2xx response (or `event: error` payload) into an [`Error`],
/// classifying retryability. Mirrors `src/services/api/errors.ts`.
/// Extract a short human-readable message from a liveness-probe response
/// body. Prefers the provider's structured error `message` field; falls back
/// to the raw text with HTML stripped. Empty for success bodies.
pub fn probe_snippet(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
        // Anthropic: {"error":{"message":…}} · OpenAI/zen: {"error":{"message":…}}
        if let Some(message) = value
            .pointer("/error/message")
            .and_then(|m| m.as_str())
            .filter(|m| !m.is_empty())
        {
            return message.chars().take(160).collect();
        }
        // Nested zen form: {"type":"error","error":{"message":…}} is covered
        // above; some gateways use {"message": …} directly.
        if let Some(message) = value
            .get("message")
            .and_then(|m| m.as_str())
            .filter(|m| !m.is_empty())
        {
            return message.chars().take(160).collect();
        }
    }
    // HTML 404 pages and other non-JSON bodies: show a compact hint.
    if trimmed.starts_with("<!") || trimmed.starts_with("<html") {
        return "non-JSON response (HTML page — likely wrong endpoint path)".to_string();
    }
    trimmed.chars().take(120).collect()
}

/// Translate a non-2xx response (or `event: error` payload) into an [`Error`],
/// classifying retryability. Mirrors `src/services/api/errors.ts`.
fn api_error_from_body(status: u16, text: &str) -> Error {
    // Body shape: {"type":"error","error":{"type":"overloaded_error","message":"..."}}
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text) {
        if let Some(err) = v.get("error").and_then(|e| e.as_object()) {
            let etype = err
                .get("type")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
            let msg = err
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            if status == 401
                || status == 403
                || etype == "authentication_error"
                || etype == "invalid_api_key"
            {
                return Error::Auth(if msg.is_empty() {
                    format!("status {status}")
                } else {
                    msg
                });
            }
            if etype == "overloaded_error" || status == 529 {
                return Error::Overloaded(msg);
            }
            if msg.contains("prompt is too long") || etype == "prompt_too_long" || status == 400 {
                // 400s are generally non-retryable; detect prompt-too-long explicitly.
                if etype == "prompt_too_long" || msg.contains("prompt is too long") {
                    return Error::PromptTooLong(msg);
                }
            }
            let kind = Error::classify_status(status);
            return Error::Api {
                status,
                message: format!("{etype}: {msg}"),
                kind,
            };
        }
    }
    if status == 401 || status == 403 {
        return Error::Auth(format!("status {status}: {text}"));
    }
    Error::Api {
        status,
        message: text.to_string(),
        kind: Error::classify_status(status),
    }
}

#[cfg(test)]
/// Serializes tests that touch process-global state (env vars, current dir).
/// `NONOCLAW_RAW_API_LOG` + `set_current_dir` are shared across the parallel
/// test process; any test that runs `build_request` / `run_turn` while the
/// raw-log env is set would write payload files into whichever directory is
/// current. Tests that set the env OR pass through `build_request` must hold
/// this lock.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sse::SseFrame;

    #[test]
    fn probe_snippet_extracts_provider_message_and_flags_html() {
        // Nested provider error (zen/Anthropic shape).
        assert_eq!(
            probe_snippet(
                r#"{"type":"error","error":{"type":"AuthError","message":"Missing API key."}}"#
            ),
            "Missing API key."
        );
        // OpenAI shape.
        assert_eq!(
            probe_snippet(r#"{"error":{"message":"Model not supported","code":404}}"#),
            "Model not supported"
        );
        // Top-level message.
        assert_eq!(
            probe_snippet(r#"{"message":"insufficient balance"}"#),
            "insufficient balance"
        );
        // HTML 404 pages collapse to a path hint, never raw markup.
        assert!(probe_snippet("<!DOCTYPE html><html>404</html>").contains("wrong endpoint path"));
        // Empty success body.
        assert_eq!(probe_snippet("  "), "");
    }

    #[test]
    fn responses_serialization_and_stream_folding() {
        // Serialization: system → instructions, user text + image, tool defs.
        let params = RequestParams {
            model: "gpt-5.6-sol".into(),
            max_tokens: 1024,
            system: vec![SystemBlock {
                kind: "text".into(),
                text: "You are helpful.".into(),
                cache_control: None,
            }],
            messages: vec![Message {
                role: nonoclaw_core::Role::User,
                content: nonoclaw_core::MessageContent::Blocks(vec![
                    ContentBlock::text("describe"),
                    ContentBlock::Image {
                        source: nonoclaw_core::ImageSource {
                            kind: "base64".into(),
                            media_type: "image/png".into(),
                            data: "aGk=".into(),
                        },
                    },
                ]),
                ts: None,
            }],
            tools: vec![],
            tool_choice: None,
            thinking: None,
            reasoning_effort: None,
            temperature: None,
            betas: vec![],
            extra_body: None,
            trace_label: None,
            session_id: None,
        };
        let body = serialize_body_responses(&params).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["model"], "gpt-5.6-sol");
        assert_eq!(parsed["instructions"], "You are helpful.");
        assert_eq!(parsed["input"][0]["content"][1]["type"], "input_image");
        assert_eq!(
            parsed["input"][0]["content"][1]["image_url"],
            "data:image/png;base64,aGk="
        );

        // Stream folding: created → text delta → function call → completed.
        let mut state = ResponsesState::default();
        let mut events: Vec<StreamEvent> = Vec::new();
        let frames = [
            r#"{"type":"response.created","response":{"id":"resp_1","model":"gpt-5.6-sol"}}"#,
            r#"{"type":"response.output_text.delta","delta":"Hi"}"#,
            r#"{"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","call_id":"call_1","name":"Read"}}"#,
            r#"{"type":"response.function_call_arguments.delta","output_index":0,"delta":"{\"path\":\"/a\"}"}"#,
            r#"{"type":"response.completed","response":{"usage":{"input_tokens":10,"output_tokens":5,"input_tokens_details":{"cached_tokens":4}}}}"#,
        ];
        for frame in frames {
            let value: serde_json::Value = serde_json::from_str(frame).unwrap();
            handle_responses_chunk(&value, &mut state, &mut |e| events.push(e.clone())).unwrap();
        }
        let output = state.finish().unwrap();
        assert_eq!(output.message_id, "resp_1");
        assert_eq!(output.usage.input_tokens, 10);
        assert_eq!(output.usage.cache_read_input_tokens, 4);
        match &output.content[0] {
            ContentBlock::Text { text, .. } => assert_eq!(text, "Hi"),
            _ => panic!("expected text"),
        }
        match &output.content[1] {
            ContentBlock::ToolUse {
                id, name, input, ..
            } => {
                assert_eq!(id, "call_1");
                assert_eq!(name, "Read");
                assert_eq!(input["path"], "/a");
            }
            _ => panic!("expected tool_use"),
        }
    }

    #[test]
    fn gemini_serialization_and_stream_folding() {
        // Serialization: role mapping, inline_data images, functionResponse names.
        let params = RequestParams {
            model: "gemini-3-pro".into(),
            max_tokens: 512,
            system: vec![SystemBlock {
                kind: "text".into(),
                text: "sys".into(),
                cache_control: None,
            }],
            messages: vec![
                Message {
                    role: nonoclaw_core::Role::Assistant,
                    content: nonoclaw_core::MessageContent::Blocks(vec![ContentBlock::ToolUse {
                        id: "call_9".into(),
                        name: "Read".into(),
                        input: serde_json::json!({"path": "/a"}),
                        cache_control: None,
                    }]),
                    ts: None,
                },
                Message {
                    role: nonoclaw_core::Role::User,
                    content: nonoclaw_core::MessageContent::Blocks(vec![
                        ContentBlock::tool_result(
                            "call_9".to_string(),
                            "file body".to_string(),
                            false,
                        ),
                        ContentBlock::Image {
                            source: nonoclaw_core::ImageSource {
                                kind: "base64".into(),
                                media_type: "image/jpeg".into(),
                                data: "aGk=".into(),
                            },
                        },
                    ]),
                    ts: None,
                },
            ],
            tools: vec![],
            tool_choice: None,
            thinking: None,
            reasoning_effort: None,
            temperature: None,
            betas: vec![],
            extra_body: None,
            trace_label: None,
            session_id: None,
        };
        let body = serialize_body_gemini(&params).unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(parsed["contents"][0]["role"], "model");
        assert_eq!(
            parsed["contents"][0]["parts"][0]["functionCall"]["name"],
            "Read"
        );
        // functionResponse must resolve name via the preceding call_id map.
        assert_eq!(
            parsed["contents"][1]["parts"][0]["functionResponse"]["name"],
            "Read"
        );
        assert_eq!(
            parsed["contents"][1]["parts"][1]["inline_data"]["mime_type"],
            "image/jpeg"
        );

        // Stream folding: text + functionCall + finishReason.
        let mut state = GeminiState::default();
        let mut events: Vec<StreamEvent> = Vec::new();
        let chunk = serde_json::json!({
            "candidates": [{
                "content": {"parts": [
                    {"text": "Hello"},
                    {"functionCall": {"name": "Bash", "args": {"cmd": "ls"}}}
                ]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 7, "candidatesTokenCount": 3}
        });
        handle_gemini_chunk(&chunk, &mut state, &mut |e| events.push(e.clone())).unwrap();
        let output = state.finish().unwrap();
        assert_eq!(output.usage.input_tokens, 7);
        assert_eq!(output.usage.output_tokens, 3);
        match &output.content[0] {
            ContentBlock::Text { text, .. } => assert_eq!(text, "Hello"),
            _ => panic!("expected text"),
        }
        match &output.content[1] {
            ContentBlock::ToolUse { name, input, .. } => {
                assert_eq!(name, "Bash");
                assert_eq!(input["cmd"], "ls");
            }
            _ => panic!("expected tool_use"),
        }
    }

    #[test]
    fn plaintext_http_base_urls_are_refused_except_loopback() {
        // Gate ④ transport: keys live in headers, so cleartext HTTP is a
        // credential leak unless the endpoint is loopback (local Ollama/vLLM).
        assert!(validate_base_url("https://api.anthropic.com").is_ok());
        assert!(validate_base_url("https://gateway.example/v1").is_ok());
        assert!(validate_base_url("http://localhost:11434").is_ok());
        assert!(validate_base_url("http://127.0.0.1:8080/v1").is_ok());
        assert!(validate_base_url("http://[::1]:8080").is_ok());

        let err = validate_base_url("http://api.anthropic.com").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("refusing plaintext HTTP"), "{msg}");

        let err = validate_base_url("ftp://example.com").unwrap_err();
        assert!(
            err.to_string()
                .contains("unsupported provider base_url scheme"),
            "{}",
            err
        );
    }

    #[test]
    fn insecure_http_optout_permits_non_loopback() {
        std::env::set_var("NONOCLAW_ALLOW_INSECURE_HTTP", "1");
        let r = validate_base_url("http://proxy.corp.example/v1");
        std::env::remove_var("NONOCLAW_ALLOW_INSECURE_HTTP");
        assert!(r.is_ok());
    }

    #[test]
    fn provider_endpoint_accepts_root_versioned_and_complete_base_urls() {
        assert_eq!(
            endpoint_url("https://api.anthropic.com", "v1/messages"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            endpoint_url("https://api.anthropic.com/v1/", "v1/messages"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            endpoint_url(
                "https://gateway.example/anthropic/v1/messages",
                "v1/messages"
            ),
            "https://gateway.example/anthropic/v1/messages"
        );
        assert_eq!(
            endpoint_url("https://gateway.example/api/v1", "v1/chat/completions"),
            "https://gateway.example/api/v1/chat/completions"
        );
        assert_eq!(
            endpoint_url("https://gateway.example/anthropic", "v1/messages"),
            "https://gateway.example/anthropic/v1/messages"
        );
        // Versioned roots beyond v1 (GLM coding endpoint .../paas/v4): the
        // endpoint's own v1 prefix must not be appended after the root.
        assert_eq!(
            endpoint_url(
                "https://open.bigmodel.cn/api/coding/paas/v4",
                "v1/chat/completions"
            ),
            "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions"
        );
        // Same-version dedup still collapses an explicit repeat.
        assert_eq!(
            endpoint_url("https://gateway.example/v3beta", "v3beta/chat/completions"),
            "https://gateway.example/v3beta/chat/completions"
        );
    }

    #[test]
    fn gemini_urls_accept_v1beta_base() {
        // OpenCode zen exposes Gemini via .../inference/go/google/v1beta; the
        // version segment is already present and must not be doubled.
        let base = "https://opencode.ai/inference/go/google/v1beta";
        let expect_stream = format!("{base}/models/gemini-4-argon:streamGenerateContent");
        let expect_once = format!("{base}/models/gemini-4-argon:generateContent");

        // Streaming shape (build_request path).
        let b = base.trim().trim_end_matches('/');
        let url = if b.contains("streamGenerateContent") {
            b.to_string()
        } else if b.ends_with("/v1")
            || b.ends_with("/v1beta")
            || b.contains("/v1/")
            || b.contains("/v1beta/")
        {
            format!("{b}/models/gemini-4-argon:streamGenerateContent")
        } else {
            format!("{b}/v1/models/gemini-4-argon:streamGenerateContent")
        };
        assert_eq!(url, expect_stream);

        // One-shot shape (probe path).
        let url = if b.contains("streamGenerateContent") || b.contains("generateContent") {
            b.to_string()
        } else if b.ends_with("/v1")
            || b.ends_with("/v1beta")
            || b.contains("/v1/")
            || b.contains("/v1beta/")
        {
            format!("{b}/models/gemini-4-argon:generateContent")
        } else {
            format!("{b}/v1/models/gemini-4-argon:generateContent")
        };
        assert_eq!(url, expect_once);

        // Unversioned root keeps the /v1 insertion.
        let root = "https://generativelanguage.googleapis.com";
        assert_eq!(
            format!("{root}/v1/models/gemini-4-argon:streamGenerateContent"),
            "https://generativelanguage.googleapis.com/v1/models/gemini-4-argon:streamGenerateContent"
        );
    }

    #[test]
    fn folds_text_and_tool_use_from_recorded_sse() {
        // A recorded stream: text + a tool_use whose input arrives in two
        // partial_json fragments, then end_turn.
        let frames: Vec<SseFrame> = vec![
            SseFrame {
                event: "message_start".into(),
                data: r#"{"message":{"id":"msg_1","usage":{"input_tokens":50,"output_tokens":1}}}"#
                    .into(),
            },
            SseFrame {
                event: "content_block_start".into(),
                data: r#"{"index":0,"content_block":{"type":"text","text":""}}"#.into(),
            },
            SseFrame {
                event: "content_block_delta".into(),
                data: r#"{"index":0,"delta":{"type":"text_delta","text":"Hello "}}"#.into(),
            },
            SseFrame {
                event: "content_block_delta".into(),
                data: r#"{"index":0,"delta":{"type":"text_delta","text":"world"}}"#.into(),
            },
            SseFrame {
                event: "content_block_stop".into(),
                data: r#"{"index":0}"#.into(),
            },
            SseFrame {
                event: "content_block_start".into(),
                data: r#"{"index":1,"content_block":{"type":"tool_use","id":"tu_1","name":"Read"}}"#
                    .into(),
            },
            SseFrame {
                event: "content_block_delta".into(),
                data: r#"{"index":1,"delta":{"type":"input_json_delta","partial_json":"{\"file_"}}"#
                    .into(),
            },
            SseFrame {
                event: "content_block_delta".into(),
                data: r#"{"index":1,"delta":{"type":"input_json_delta","partial_json":"path\":\"/a\"}"}}"#
                    .into(),
            },
            SseFrame {
                event: "content_block_stop".into(),
                data: r#"{"index":1}"#.into(),
            },
            SseFrame {
                event: "message_delta".into(),
                data: r#"{"delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":42}}"#.into(),
            },
            SseFrame {
                event: "message_stop".into(),
                data: "{}".into(),
            },
        ];

        let mut message_id = String::new();
        let mut model = String::new();
        let mut usage = Usage::default();
        let mut stop_reason: Option<StopReason> = None;
        let mut blocks: BTreeMap<usize, BlockBuilder> = BTreeMap::new();
        let mut events: Vec<StreamEvent> = Vec::new();
        let mut cb = |e: &StreamEvent| events.push(e.clone());

        for f in &frames {
            handle_frame(
                f,
                &mut message_id,
                &mut model,
                &mut usage,
                &mut stop_reason,
                &mut blocks,
                &mut cb,
            )
            .unwrap();
        }

        assert_eq!(message_id, "msg_1");
        assert_eq!(usage.input_tokens, 50);
        assert_eq!(usage.output_tokens, 42);
        assert_eq!(stop_reason, Some(StopReason::ToolUse));

        let content: Vec<ContentBlock> = blocks
            .into_values()
            .map(|b| b.finalize().unwrap())
            .collect();
        assert_eq!(content.len(), 2);
        match &content[0] {
            ContentBlock::Text { text, .. } => assert_eq!(text, "Hello world"),
            _ => panic!("expected text block"),
        }
        match &content[1] {
            ContentBlock::ToolUse {
                id, name, input, ..
            } => {
                assert_eq!(id, "tu_1");
                assert_eq!(name, "Read");
                assert_eq!(input["file_path"], "/a");
            }
            _ => panic!("expected tool_use block"),
        }
        // Text deltas were streamed live.
        assert!(events
            .iter()
            .any(|e| matches!(e, StreamEvent::TextDelta { text } if text == "world")));
    }

    #[test]
    fn classifies_overloaded_as_retryable() {
        let e = api_error_from_body(
            529,
            r#"{"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#,
        );
        assert!(e.is_retryable());
        assert!(matches!(e, Error::Overloaded(_)));
    }

    #[test]
    fn classifies_prompt_too_long() {
        let e = api_error_from_body(
            400,
            r#"{"type":"error","error":{"type":"prompt_too_long","message":"prompt is too long"}}"#,
        );
        assert!(matches!(e, Error::PromptTooLong(_)));
        assert!(!e.is_retryable());
    }

    fn fixture_params() -> RequestParams {
        RequestParams {
            model: "fixture-model".into(),
            max_tokens: 128,
            system: vec![],
            messages: vec![Message::user(nonoclaw_core::MessageContent::from_blocks(
                vec![
                    ContentBlock::Text {
                        text: "inspect".into(),
                        cache_control: None,
                    },
                    ContentBlock::Image {
                        source: nonoclaw_core::ImageSource {
                            kind: "base64".into(),
                            media_type: "image/png".into(),
                            data: "aW1hZ2U=".into(),
                        },
                    },
                ],
            ))],
            tools: vec![ToolSchema {
                name: "Read".into(),
                description: "read a file".into(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": {"file_path": {"type": "string"}}
                }),
                cache_control: None,
            }],
            tool_choice: Some(ToolChoice::Auto),
            thinking: None,
            reasoning_effort: None,
            temperature: None,
            betas: vec![],
            extra_body: None,
            trace_label: Some("provider-fixture".into()),
            session_id: None,
        }
    }

    #[test]
    fn anthropic_breakpoint_cap_drops_oldest_system_markers_first() {
        // Engine worst case: 3 system breakpoints + 1 tool breakpoint + 1
        // rolling message breakpoint = 5 > the provider cap of 4. The cap
        // enforcer must keep the deepest (rolling) markers and drop the
        // oldest system marker.
        let cc = || {
            Some(CacheControl {
                kind: nonoclaw_core::CacheControlKind::Ephemeral,
            })
        };
        let mut params = fixture_params();
        params.system = vec![
            SystemBlock {
                kind: "text".into(),
                text: "identity".into(),
                cache_control: cc(),
            },
            SystemBlock {
                kind: "text".into(),
                text: "project".into(),
                cache_control: cc(),
            },
            SystemBlock {
                kind: "text".into(),
                text: "memory".into(),
                cache_control: cc(),
            },
        ];
        params.tools[0].cache_control = cc();
        params.messages = vec![Message {
            role: nonoclaw_core::Role::User,
            content: nonoclaw_core::MessageContent::Blocks(vec![ContentBlock::Text {
                text: "rolling tail".into(),
                cache_control: cc(),
            }]),
            ts: None,
        }];
        let body: serde_json::Value =
            serde_json::from_str(&serialize_body_anthropic(&params).unwrap()).unwrap();
        let count = serde_json::to_string(&body)
            .unwrap()
            .matches("cache_control")
            .count();
        assert_eq!(count, 4, "exactly the cap of 4 breakpoints must survive");
        // The rolling message breakpoint survives...
        assert!(!body["messages"][0]["content"][0]["cache_control"].is_null());
        // ...all three system markers survive (tools→system→messages prefix
        // order means every system marker subsumes the tool marker)...
        assert!(!body["system"][0]["cache_control"].is_null());
        assert!(!body["system"][1]["cache_control"].is_null());
        assert!(!body["system"][2]["cache_control"].is_null());
        // ...so the redundant TOOL breakpoint is the one dropped.
        assert!(body["tools"][0]["cache_control"].is_null());
    }

    #[test]
    fn anthropic_fixture_preserves_thinking_cache_usage_and_tools() {
        let mut parser = SseParser::new();
        parser.feed_str(include_str!("../tests/fixtures/anthropic_stream.sse"));
        let mut state = AnthropicState::default();
        let mut events = Vec::new();
        while let Some(frame) = parser.next_frame() {
            handle_frame(
                &frame,
                &mut state.message_id,
                &mut state.model,
                &mut state.usage,
                &mut state.stop_reason,
                &mut state.blocks,
                &mut |event| events.push(event.clone()),
            )
            .unwrap();
        }
        let output = state.finish().unwrap();
        assert_eq!(output.model, "claude-fixture");
        assert_eq!(output.usage.cache_creation_input_tokens, 7);
        assert_eq!(output.usage.cache_read_input_tokens, 5);
        assert!(matches!(output.content[0], ContentBlock::Thinking { .. }));
        assert!(matches!(
            &output.content[2],
            ContentBlock::ToolUse { input, .. } if input["file_path"] == "/tmp/a"
        ));
        assert!(events.iter().any(
            |event| matches!(event, StreamEvent::ThinkingDelta { thinking } if thinking == "checking")
        ));
    }

    #[test]
    fn openai_stream_reasoning_content_and_truncated_tool_arguments() {
        // Zen ox-alpha (x-preview-f-free) streams `delta.reasoning_content`
        // before the visible content, and a truncated stream can leave partial
        // tool-call JSON. Both must degrade gracefully, not kill the turn.
        let frames = [
            r#"{"id":"1","model":"x-preview-f-free","choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"The user asks"}}]}"#,
            r#"{"id":"1","model":"x-preview-f-free","choices":[{"index":0,"delta":{"content":"北京晴"}}]}"#,
            r#"{"id":"1","model":"x-preview-f-free","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":"}}]}}]}"#,
            // stream cut here — arguments JSON is incomplete
        ];
        let mut state = OpenAiState::default();
        let mut events = Vec::new();
        for frame in frames {
            let value: serde_json::Value = serde_json::from_str(frame).unwrap();
            handle_openai_chunk(&value, &mut state, &mut |e| events.push(e.clone())).unwrap();
        }
        // reasoning_content surfaced as ThinkingDelta
        assert!(events.iter().any(|e| matches!(
            e,
            StreamEvent::ThinkingDelta { thinking } if thinking == "The user asks"
        )));
        // finish() no longer fails on truncated arguments
        let output = state.finish().unwrap();
        assert!(matches!(
            &output.content[0],
            ContentBlock::Text { text, .. } if text == "北京晴"
        ));
        match &output.content[1] {
            ContentBlock::ToolUse { name, input, .. } => {
                assert_eq!(name, "get_weather");
                // degraded to _partial_json passthrough instead of an error
                assert!(input.get("_partial_json").is_some());
            }
            _ => panic!("expected tool_use"),
        }
    }

    #[test]
    fn openai_fixture_streams_text_incremental_tool_arguments_and_usage() {
        let mut parser = SseParser::new();
        parser.feed_str(include_str!("../tests/fixtures/openai_stream.sse"));
        let mut state = OpenAiState::default();
        let mut events = Vec::new();
        while let Some(frame) = parser.next_frame() {
            if frame.data.trim() != "[DONE]" {
                let value: serde_json::Value = serde_json::from_str(&frame.data).unwrap();
                handle_openai_chunk(&value, &mut state, &mut |event| events.push(event.clone()))
                    .unwrap();
            }
        }
        let output = state.finish().unwrap();
        assert_eq!(output.model, "gpt-fixture");
        assert_eq!(output.stop_reason, Some(StopReason::ToolUse));
        assert_eq!(output.usage.input_tokens, 12);
        assert_eq!(output.usage.output_tokens, 8);
        assert_eq!(output.usage.cache_read_input_tokens, 4);
        assert!(matches!(
            &output.content[0],
            ContentBlock::Text { text, .. } if text == "Hello"
        ));
        assert!(matches!(
            &output.content[1],
            ContentBlock::ToolUse { input, .. } if input["file_path"] == "/tmp/a"
        ));
        let argument_deltas = events
            .iter()
            .filter(|event| matches!(event, StreamEvent::ToolUseInputDelta { .. }))
            .count();
        assert_eq!(argument_deltas, 2);
    }

    #[test]
    fn openai_finish_reason_network_error_is_retryable_stream_failure() {
        // Regression (2026-08-23, live capture from opencode zen x-preview-f-free):
        // the gateway reports upstream network failure as a well-formed SSE frame
        // with finish_reason "network_error" followed by [DONE]. It must surface
        // as a retryable StreamFailure, NOT a normal end-of-turn — otherwise the
        // engine treats the empty response as a final answer and discards the run.
        let frame = serde_json::json!({
            "id": "20260823120651473fa56d928d44ac",
            "model": "x-preview-f-free",
            "choices": [{
                "index": 0,
                "finish_reason": "network_error",
                "delta": { "role": "assistant", "content": "" }
            }]
        });
        let mut state = OpenAiState::default();
        let mut events = Vec::new();
        let result = handle_openai_chunk(&frame, &mut state, &mut |e| events.push(e.clone()));
        let failure = result.expect_err("network_error must fail the stream");
        // StreamFailure → core Error must classify as retryable so the engine's
        // retry loop (6 attempts, 90s budget) gets a chance to recover.
        let core_error = failure.into_core();
        assert!(core_error.is_retryable(), "got: {core_error:?}");
    }

    #[test]
    fn request_formats_cover_images_tools_and_anthropic_prompt_caching() {
        let mut params = fixture_params();
        let openai: serde_json::Value =
            serde_json::from_str(&serialize_body_openai(&params).unwrap()).unwrap();
        assert_eq!(openai["stream"], true);
        assert_eq!(openai["stream_options"]["include_usage"], true);
        assert_eq!(openai["messages"][0]["content"][1]["type"], "image_url");
        assert_eq!(openai["tools"][0]["function"]["name"], "Read");

        params.system.push(SystemBlock {
            kind: "text".into(),
            text: "cached system".into(),
            cache_control: Some(CacheControl {
                kind: nonoclaw_core::CacheControlKind::Ephemeral,
            }),
        });
        params.tools[0].cache_control = Some(CacheControl {
            kind: nonoclaw_core::CacheControlKind::Ephemeral,
        });
        let anthropic: serde_json::Value =
            serde_json::from_str(&serialize_body_anthropic(&params).unwrap()).unwrap();
        assert_eq!(anthropic["stream"], true);
        assert_eq!(anthropic["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(anthropic["tools"][0]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn openai_cache_strategy_counts_deepseek_hits_and_reports_usage() {
        // OpenAI-format providers report cache hits under different field
        // names. DeepSeek "Context Caching on Disk": prompt_cache_hit_tokens /
        // prompt_cache_miss_tokens at the `usage` level (siblings of
        // prompt_tokens_details), where hit + miss == prompt_tokens.
        let mut state = OpenAiState::default();
        let mut events = Vec::new();
        let frame = r#"{"id":"x","model":"deepseek-chat","usage":{"prompt_tokens":100,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":0},"prompt_cache_hit_tokens":60,"prompt_cache_miss_tokens":40},"choices":[]}"#;
        let value: serde_json::Value = serde_json::from_str(frame).unwrap();
        handle_openai_chunk(&value, &mut state, &mut |event| events.push(event.clone())).unwrap();
        assert_eq!(state.usage.cache_read_input_tokens, 60);
        assert_eq!(state.usage.input_tokens, 100);

        // Standard OpenAI / vLLM name for the same quantity.
        let mut state2 = OpenAiState::default();
        let frame2 = r#"{"id":"y","model":"gpt-4o","usage":{"prompt_tokens":100,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":70}},"choices":[]}"#;
        let value2: serde_json::Value = serde_json::from_str(frame2).unwrap();
        handle_openai_chunk(&value2, &mut state2, &mut |_| {}).unwrap();
        assert_eq!(state2.usage.cache_read_input_tokens, 70);
    }

    #[test]
    fn cache_hit_rate_uses_billable_base_per_provider_semantics() {
        // Real GLM-5.3 traffic captured 2026-08-16 (raw API log, turn 1):
        // message_delta reports input_tokens=116380 EXCLUDING the sibling
        // cache_read_input_tokens=9216. The naive cache_read/input formula
        // yields 7.9% here — but for high-hit sessions it EXCEEDS 100%
        // (observed 532% in persisted cumulative_usage), which the frontend
        // then clamps to a permanent "100% hit". The billable base for
        // Anthropic semantics is input + cache_read + cache_write.
        let glm_turn = nonoclaw_core::Usage {
            input_tokens: 116_380,
            output_tokens: 196,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 9_216,
        };
        let anthropic = usage_json_with_base(
            &glm_turn,
            glm_turn.input_tokens
                + glm_turn.cache_read_input_tokens
                + glm_turn.cache_creation_input_tokens,
        );
        let expected = 9_216_f64 / (116_380 + 9_216) as f64 * 100.0;
        assert_eq!(anthropic["cache_hit_rate_pct"].as_f64().unwrap(), expected);
        assert!(expected < 8.0);

        // A hypothetical high-hit Anthropic turn: 90% of the prompt served
        // from cache must give ~90%, never >100%.
        let high_hit = nonoclaw_core::Usage {
            input_tokens: 10_000,
            output_tokens: 100,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 90_000,
        };
        let rate = usage_json_with_base(
            &high_hit,
            high_hit.input_tokens
                + high_hit.cache_read_input_tokens
                + high_hit.cache_creation_input_tokens,
        )["cache_hit_rate_pct"]
            .as_f64()
            .unwrap();
        assert!((rate - 90.0).abs() < 0.01, "got {rate}");

        // OpenAI semantics: prompt_tokens already includes cached tokens, so
        // the base is input_tokens alone (no sum, no double-count).
        let openai = usage_json_with_base(&glm_turn, glm_turn.input_tokens);
        assert_eq!(
            openai["cache_hit_rate_pct"].as_f64().unwrap(),
            9_216_f64 / 116_380.0 * 100.0
        );
    }

    #[test]
    fn openai_cache_strategy_injects_provider_hints_via_extra_body() {
        let mut params = fixture_params();
        // DeepSeek-style explicit cache hint (harmless on providers that
        // ignore it; meaningful on those that honor it).
        params.extra_body = Some(serde_json::json!({"prompt_cache": true}));
        let openai: serde_json::Value =
            serde_json::from_str(&serialize_body_openai(&params).unwrap()).unwrap();
        assert_eq!(openai["prompt_cache"], true);
        assert_eq!(openai["stream_options"]["include_usage"], true);

        // The hint must never leak into the Anthropic payload.
        let anthropic: serde_json::Value =
            serde_json::from_str(&serialize_body_anthropic(&params).unwrap()).unwrap();
        assert!(anthropic.get("prompt_cache").is_none());
    }

    #[test]
    fn anthropic_serializer_strips_session_ts_from_messages() {
        // Session-transcript `ts` is local metadata for replay timing; if it
        // reached the provider it would 400 strict schemas and shift the
        // prompt-cache prefix every turn.
        let mut params = fixture_params();
        params.messages = vec![Message {
            role: nonoclaw_core::Role::User,
            content: nonoclaw_core::MessageContent::from_text("hi"),
            ts: Some(1_700_000_000_000),
        }];
        let body: serde_json::Value =
            serde_json::from_str(&serialize_body_anthropic(&params).unwrap()).unwrap();
        let encoded = body.to_string();
        assert!(
            !encoded.contains("\"ts\""),
            "session ts leaked into anthropic payload: {encoded}"
        );
        assert!(body["messages"][0]["content"].is_string());
    }

    #[test]
    fn anthropic_serializer_strips_empty_text_blocks() {
        // Session 1d2a7671 regression: an assistant turn recorded with an
        // empty text block (SSE content_block_start that never received a
        // text_delta) 400s on strict Anthropic-compatible endpoints with
        // "text content is empty". The serializer must drop such blocks so
        // pre-fix sessions replay cleanly.
        let mut params = fixture_params();
        params.messages = vec![
            Message {
                role: nonoclaw_core::Role::User,
                content: nonoclaw_core::MessageContent::Text("hi".into()),
                ts: None,
            },
            Message {
                role: nonoclaw_core::Role::Assistant,
                content: nonoclaw_core::MessageContent::Blocks(vec![
                    ContentBlock::Text {
                        text: "before".into(),
                        cache_control: None,
                    },
                    ContentBlock::Text {
                        text: String::new(),
                        cache_control: None,
                    },
                    ContentBlock::Text {
                        text: "after".into(),
                        cache_control: None,
                    },
                    ContentBlock::ToolUse {
                        id: "tu_1".into(),
                        name: "Read".into(),
                        input: serde_json::json!({}),
                        cache_control: None,
                    },
                ]),
                ts: None,
            },
        ];
        let body: serde_json::Value =
            serde_json::from_str(&serialize_body_anthropic(&params).unwrap()).unwrap();
        let blocks = body["messages"][1]["content"].as_array().unwrap();
        let texts: Vec<&str> = blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect();
        assert_eq!(texts, vec!["before", "after"], "empty text block leaked");
        // Non-text blocks must survive the filter.
        assert!(blocks.iter().any(|b| b["type"] == "tool_use"));
    }

    #[test]
    fn anthropic_stream_drops_unfilled_empty_text_block() {
        // content_block_start for a text block that never receives a
        // text_delta must not emit an empty Text block into the message
        // content (the upstream source of the poisoned transcripts).
        let frames: Vec<SseFrame> = vec![
            SseFrame {
                event: "content_block_start".into(),
                data: r#"{"index":0,"content_block":{"type":"text","text":""}}"#.into(),
            },
            SseFrame {
                event: "content_block_stop".into(),
                data: r#"{"index":0}"#.into(),
            },
            SseFrame {
                event: "content_block_start".into(),
                data: r#"{"index":1,"content_block":{"type":"text","text":""}}"#.into(),
            },
            SseFrame {
                event: "content_block_delta".into(),
                data: r#"{"index":1,"delta":{"type":"text_delta","text":"real"}}"#.into(),
            },
            SseFrame {
                event: "content_block_stop".into(),
                data: r#"{"index":1}"#.into(),
            },
        ];

        let mut message_id = String::new();
        let mut model = String::new();
        let mut usage = Usage::default();
        let mut stop_reason: Option<StopReason> = None;
        let mut blocks: BTreeMap<usize, BlockBuilder> = BTreeMap::new();
        let mut events: Vec<StreamEvent> = Vec::new();
        let mut cb = |e: &StreamEvent| events.push(e.clone());

        for f in &frames {
            handle_frame(
                f,
                &mut message_id,
                &mut model,
                &mut usage,
                &mut stop_reason,
                &mut blocks,
                &mut cb,
            )
            .unwrap();
        }

        let state = AnthropicState {
            message_id,
            model,
            usage,
            stop_reason,
            blocks,
        };
        let outcome = state.finish().expect("stream should finish cleanly");
        let texts: Vec<&str> = outcome
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["real"], "empty text block leaked into content");
    }

    #[test]
    fn openai_serializer_strips_anthropic_cache_markers_from_tool_blocks() {
        // The engine's rolling breakpoint lands on tool_use / tool_result
        // blocks (Anthropic accepts cache_control on every block kind).
        // OpenAI-compatible endpoints have no such field — automatic prefix
        // caching needs no markers — so the serializer must not leak the
        // Anthropic field into the OpenAI payload.
        let mut params = fixture_params();
        let cc = Some(CacheControl {
            kind: nonoclaw_core::CacheControlKind::Ephemeral,
        });
        params.messages = vec![Message {
            role: nonoclaw_core::Role::Assistant,
            content: nonoclaw_core::MessageContent::Blocks(vec![ContentBlock::ToolUse {
                id: "tu_x".into(),
                name: "Read".into(),
                input: serde_json::json!({}),
                cache_control: cc,
            }]),
            ts: None,
        }];
        let openai_str = serialize_body_openai(&params).unwrap();
        assert!(
            !openai_str.contains("cache_control"),
            "cache_control must not leak into OpenAI payloads: {openai_str}"
        );
    }

    #[test]
    fn openai_cache_usage_is_reported_as_supported() {
        let client = Client::new(
            Some("fixture-key".into()),
            None,
            "http://127.0.0.1:1".into(),
        )
        .unwrap()
        .with_format(ApiFormat::OpenAI);
        assert!(
            client.capabilities().cache_usage.is_supported(),
            "cache_usage must be supported for OpenAI-format providers (we count cached tokens)"
        );
        // Breakpoints stay unsupported: no cache_control wire field.
        assert!(!client.capabilities().prompt_caching.is_supported());
    }

    #[test]
    fn unsupported_openai_capabilities_are_explicit_before_network_io() {
        let client = Client::new(
            Some("fixture-key".into()),
            None,
            "http://127.0.0.1:1".into(),
        )
        .unwrap()
        .with_format(ApiFormat::OpenAI);
        assert!(!client.capabilities().thinking.is_supported());
        assert!(!client.capabilities().prompt_caching.is_supported());
        let mut params = fixture_params();
        params.thinking = Some(ThinkingConfig::adaptive());
        let error = client.validate_capabilities(&params).unwrap_err();
        assert_eq!(error.code, crate::ProviderErrorCode::Capability);
        assert_eq!(error.feature, Some(ProviderFeature::Thinking));
    }

    #[test]
    fn deepseek_vision_over_openai_format_supports_images() {
        // `deepseek-v4-flash-vision-exp` is a vision model exposed over the
        // OpenAI Chat Completions endpoint (`/chat/completions`), which accepts
        // `image_url` parts. The old name/domain hardcode wrongly disabled
        // images for ANY deepseek model; the fix keeps images for the OpenAI
        // wire format and only disables them on DeepSeek's Anthropic endpoint.
        let deepseek_openai = Client::new(
            Some("fixture-key".into()),
            None,
            "https://api.deepseek.com".into(),
        )
        .unwrap()
        .with_format(ApiFormat::OpenAI);
        assert!(deepseek_openai
            .capabilities_for_model("deepseek-v4-flash-vision-exp")
            .images
            .is_supported());

        // DeepSeek routed over the Anthropic wire format must still drop images.
        let deepseek_anthropic = Client::new(
            Some("fixture-key".into()),
            None,
            "https://api.deepseek.com/anthropic".into(),
        )
        .unwrap();
        assert!(!deepseek_anthropic
            .capabilities_for_model("deepseek-v4-pro")
            .images
            .is_supported());
    }

    #[test]
    fn deepseek_capabilities_disable_images_without_affecting_native_anthropic() {
        let deepseek = Client::new(
            Some("fixture-key".into()),
            None,
            "https://api.deepseek.com/anthropic".into(),
        )
        .unwrap();
        assert!(!deepseek
            .capabilities_for_model("deepseek-v4-pro")
            .images
            .is_supported());

        let proxied_deepseek = Client::new(
            Some("fixture-key".into()),
            None,
            "https://proxy.example.test/anthropic".into(),
        )
        .unwrap();
        assert!(!proxied_deepseek
            .capabilities_for_model("deepseek-v4-pro")
            .images
            .is_supported());

        let anthropic = Client::new(
            Some("fixture-key".into()),
            None,
            "https://api.anthropic.com".into(),
        )
        .unwrap();
        assert!(anthropic
            .capabilities_for_model("claude-sonnet-4-5-20250929")
            .images
            .is_supported());
    }

    #[test]
    fn deepseek_v4_pro_openai_wire_is_text_only() {
        // docs/deepseek-intel-2026-10.md L149: `deepseek-v4-pro` is the
        // flagship **text-only** model; only `deepseek-flash` takes images.
        // The OpenAI-wire passthrough previously marked every DeepSeek model
        // image-capable, so V4-Pro requests carried image blocks upstream and
        // died with provider 400s instead of being stripped locally.
        let deepseek_openai = Client::new(
            Some("fixture-key".into()),
            None,
            "https://api.deepseek.com".into(),
        )
        .unwrap()
        .with_format(ApiFormat::OpenAI);
        assert!(
            !deepseek_openai
                .capabilities_for_model("deepseek-v4-pro")
                .images
                .is_supported(),
            "V4-Pro on the OpenAI wire must be text-only"
        );
        // The Flash sibling keeps image support on the same wire.
        assert!(
            deepseek_openai
                .capabilities_for_model("deepseek-flash")
                .images
                .is_supported(),
            "Flash on the OpenAI wire must keep images"
        );
    }

    #[test]
    fn normalizes_anthropic_and_openai_error_fixtures() {
        let overloaded =
            api_error_from_body(529, include_str!("../tests/fixtures/anthropic_error.json"));
        assert!(matches!(overloaded, Error::Overloaded(_)));
        assert!(overloaded.is_retryable());

        let rate_limit =
            api_error_from_body(429, include_str!("../tests/fixtures/openai_error.json"));
        let normalized = ProviderError::from_core(&rate_limit, "start_stream");
        assert_eq!(normalized.code, crate::ProviderErrorCode::RateLimit);
        assert!(normalized.retryable);
    }

    async fn spawn_chunked_fixture(
        first_sse: &'static str,
        malformed_tail: bool,
    ) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0_u8; 8192];
            let _ = socket.read(&mut request).await.unwrap();
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
                )
                .await
                .unwrap();
            let chunk = format!("{:X}\r\n{}\r\n", first_sse.len(), first_sse);
            socket.write_all(chunk.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            if malformed_tail {
                socket.write_all(b"20\r\ntruncated").await.unwrap();
            } else {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        });
        (format!("http://{address}"), task)
    }

    #[tokio::test]
    async fn pre_stream_retry_is_bounded_and_emits_trace_event() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0_u8; 8192];
                let _ = socket.read(&mut request).await.unwrap();
                if attempt == 0 {
                    let body = include_str!("../tests/fixtures/anthropic_error.json");
                    let response = format!(
                        "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                } else {
                    let body = include_str!("../tests/fixtures/openai_stream.sse");
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                }
            }
        });
        let client = Client::new(
            Some("fixture-key".into()),
            None,
            format!("http://{address}"),
        )
        .unwrap()
        .with_format(ApiFormat::OpenAI)
        .with_retry(RetryConfig {
            max_attempts: 2,
            initial_backoff: std::time::Duration::from_millis(1),
            max_backoff: std::time::Duration::from_millis(1),
            max_elapsed: std::time::Duration::from_secs(1),
            jitter_percent: 20,
        });
        let mut events = Vec::new();
        let output = client
            .run_turn(&fixture_params(), |event| events.push(event.clone()))
            .await
            .unwrap();
        server.await.unwrap();
        assert_eq!(output.message_id, "chatcmpl_fixture");
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::RetryScheduled { attempt: 2, delay_ms, .. } if *delay_ms <= 1
        )));
    }

    #[tokio::test]
    async fn cancellation_preserves_received_partial_content() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let first = "data: {\"id\":\"cancelled\",\"model\":\"gpt-fixture\",\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n";
        let (base_url, server) = spawn_chunked_fixture(first, false).await;
        let client = Client::new(Some("fixture-key".into()), None, base_url)
            .unwrap()
            .with_format(ApiFormat::OpenAI);
        let cancel = CancellationToken::new();
        let cancel_from_event = cancel.clone();
        let failure = client
            .run_turn_with_cancel(
                &fixture_params(),
                move |event| {
                    if matches!(event, StreamEvent::TextDelta { .. }) {
                        cancel_from_event.cancel();
                    }
                },
                cancel,
            )
            .await
            .unwrap_err();
        server.abort();
        assert_eq!(failure.error.code, crate::ProviderErrorCode::Cancelled);
        assert!(matches!(
            &failure.partial.content[0],
            ContentBlock::Text { text, .. } if text == "partial"
        ));
    }

    #[tokio::test]
    async fn mid_stream_transport_failure_returns_structured_partial_output() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let first = "data: {\"id\":\"broken\",\"model\":\"gpt-fixture\",\"choices\":[{\"delta\":{\"content\":\"kept\"},\"finish_reason\":null}]}\n\n";
        let (base_url, server) = spawn_chunked_fixture(first, true).await;
        let client = Client::new(Some("fixture-key".into()), None, base_url)
            .unwrap()
            .with_format(ApiFormat::OpenAI);
        let mut events = Vec::new();
        let failure = client
            .run_turn_with_cancel(
                &fixture_params(),
                |event| events.push(event.clone()),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();
        server.await.unwrap();
        assert_eq!(failure.error.code, crate::ProviderErrorCode::Stream);
        assert!(failure.error.retryable);
        assert!(matches!(
            &failure.partial.content[0],
            ContentBlock::Text { text, .. } if text == "kept"
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::StreamError { partial, .. } if !partial.content.is_empty()
        )));
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use nonoclaw_core::MessageContent;

    #[test]
    fn prompt_diagnostic_metadata_omits_all_raw_content_and_secrets() {
        // **Validates: Requirements 9.8, 11.1**
        assert!(!prompt_log_requested(None));
        assert!(!prompt_log_requested(Some("0")));
        assert!(!prompt_log_requested(Some("false")));
        assert!(prompt_log_requested(Some("1")));
        assert!(prompt_log_requested(Some("TRUE")));

        let params = RequestParams {
            model: "fixture-model".into(),
            max_tokens: 42,
            system: vec![SystemBlock {
                kind: "text".into(),
                text: "system secret sk-proj-system".into(),
                cache_control: None,
            }],
            messages: vec![Message::user(MessageContent::from_text(
                "raw user prompt Bearer user-secret",
            ))],
            tools: vec![ToolSchema {
                name: "Read".into(),
                description: "secret tool instructions".into(),
                input_schema: serde_json::json!({"type":"object"}),
                cache_control: None,
            }],
            tool_choice: None,
            thinking: None,
            reasoning_effort: None,
            temperature: None,
            betas: vec![],
            extra_body: None,
            trace_label: Some("fixture/../../trace".into()),
            session_id: None,
        };
        let encoded = redacted_prompt_metadata(&params).to_string();
        assert!(encoded.contains("fixture-model"));
        assert!(encoded.contains("REDACTED PROMPT CONTENT"));
        for forbidden in [
            "sk-proj-system",
            "raw user prompt",
            "user-secret",
            "secret tool instructions",
        ] {
            assert!(!encoded.contains(forbidden), "leaked {forbidden}");
        }
    }

    #[test]
    fn raw_api_logger_writes_request_frames_and_summary_when_enabled() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);

        let params = RequestParams {
            model: "fixture-model".into(),
            max_tokens: 42,
            system: vec![SystemBlock {
                kind: "text".into(),
                text: "system prompt body".into(),
                cache_control: None,
            }],
            messages: vec![Message::user(MessageContent::from_text("raw user prompt"))],
            tools: vec![],
            tool_choice: None,
            thinking: None,
            reasoning_effort: None,
            temperature: None,
            betas: vec![],
            extra_body: None,
            trace_label: Some("sess-abc:turn-3".into()),
            session_id: None,
        };

        let original_cwd = std::env::current_dir().unwrap();
        let tmp = std::env::temp_dir().join(format!(
            "nonoclaw-raw-api-log-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        // Restore cwd and remove ONLY the temp dir on drop — never the original
        // cwd (a previous version removed `original_cwd`, deleting the crate).
        struct DirGuard {
            original: std::path::PathBuf,
            tmp: std::path::PathBuf,
        }
        impl Drop for DirGuard {
            fn drop(&mut self) {
                let _ = std::env::set_current_dir(&self.original);
                let _ = std::fs::remove_dir_all(&self.tmp);
            }
        }
        let _guard = DirGuard {
            original: original_cwd,
            tmp: tmp.clone(),
        };
        // Serialize against tests that also touch the process-global env/cwd.
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        std::env::set_current_dir(&tmp).unwrap();
        std::env::set_var("NONOCLAW_RAW_API_LOG", "1");

        let logger = RawApiLogger::create(
            &params,
            "https://fixture.example/v1/chat/completions",
            &serialize_body_openai(&params).unwrap(),
            "openai",
        )
        .expect("logger should be created when env var is set");

        logger.append_frame(b"data: {\"usage\":{}}\n\n");
        logger.write_summary(
            "openai",
            serde_json::json!({"outcome": "ok", "usage": usage_json_with_base(&Default::default(), 0)}),
        );

        let log_dir = tmp.join(".nonoclaw/logs/api");
        let names: Vec<String> = std::fs::read_dir(&log_dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 3, "request + resp + summary: {names:?}");
        let request_file = names.iter().find(|n| n.ends_with(".request.json")).unwrap();
        let request_text = std::fs::read_to_string(log_dir.join(request_file)).unwrap();
        // Full-fidelity diagnostics: prompt content IS present (that is the point).
        assert!(request_text.contains("raw user prompt"));
        assert!(request_text.contains("fixture-model"));
        assert!(!request_text.contains("Bearer"), "keys never logged");

        let summary_file = names.iter().find(|n| n.ends_with(".summary.json")).unwrap();
        let summary_text = std::fs::read_to_string(log_dir.join(summary_file)).unwrap();
        assert!(summary_text.contains("nonoclaw-raw-api-summary-v1"));
        assert!(summary_text.contains("cache_hit_rate_pct"));

        let sse_file = names.iter().find(|n| n.ends_with(".resp.sse")).unwrap();
        let sse_text = std::fs::read_to_string(log_dir.join(sse_file)).unwrap();
        assert!(sse_text.contains("data: {\"usage\":{}}"));

        // Trace label sanitized into the file stem.
        assert!(request_file.contains("sess-abc-turn-3"));

        std::env::remove_var("NONOCLAW_RAW_API_LOG");
        assert!(RawApiLogger::create(&params, "https://x", "{}", "openai").is_none());
    }

    #[test]
    fn api_key_lives_in_header_never_in_body() {
        // Gate ② negative control at the wire boundary: the API key goes into
        // `x-api-key` / `Authorization` headers only, never into the
        // serialized body — regardless of what the prompt says. This is the
        // property that "header/body separation" must hold under adversarial
        // prompts too.
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // Keep raw logging off so this test never writes payload files (env
        // var is process-global; `raw_api_logger_writes` turns it on).
        let had_raw = std::env::var_os("NONOCLAW_RAW_API_LOG");
        std::env::remove_var("NONOCLAW_RAW_API_LOG");

        let secret = "sk-ant-api03-SUPERSECRETKEY1234567890";
        let client = Client::new(
            Some(secret.into()),
            None,
            "https://api.anthropic.com".into(),
        )
        .unwrap();
        let params = RequestParams {
            model: "test-model".into(),
            max_tokens: 64,
            system: vec![SystemBlock {
                kind: "text".into(),
                text: "You are helpful.".into(),
                cache_control: None,
            }],
            messages: vec![Message {
                role: nonoclaw_core::Role::User,
                content: nonoclaw_core::MessageContent::from_text("hi"),
                ts: None,
            }],
            tools: vec![],
            tool_choice: None,
            thinking: None,
            reasoning_effort: None,
            temperature: None,
            betas: vec![],
            extra_body: None,
            trace_label: None,
            session_id: None,
        };
        let (builder, _logger) = client.build_request(&params).unwrap();
        let req = builder.build().unwrap();
        assert_eq!(
            req.headers().get("x-api-key").and_then(|v| v.to_str().ok()),
            Some(secret),
            "key must ride in the x-api-key header"
        );
        let body_bytes = req.body().and_then(|b| b.as_bytes()).unwrap_or_default();
        let body = String::from_utf8_lossy(body_bytes);
        assert!(!body.contains(secret), "api key leaked into body: {body}");
        assert!(
            !body.contains("x-api-key"),
            "header name leaked into body: {body}"
        );

        if let Some(v) = had_raw {
            std::env::set_var("NONOCLAW_RAW_API_LOG", v);
        }
    }
}
