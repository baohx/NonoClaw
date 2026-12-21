//! Canonical configuration loading, merging, validation, and provenance.
//!
//! File I/O is confined to [`load_resolved_config`]. The merge itself is the
//! pure [`resolve_layers`] function, making precedence and collection rules
//! deterministic and directly testable.
//!
//! Precedence (low to high): user settings, project settings, project-local
//! settings, explicit `--settings`, standalone project MCP, explicit
//! `--mcp-config`, then per-run CLI/Web overrides.
//!
//! Merge rules:
//! - scalar values: highest-precedence present value wins;
//! - `permissions.allow` / `permissions.deny`: concatenate, sort, and dedupe;
//! - `models`: highest-precedence complete array replaces the prior array;
//! - `hooks`: recursively merge objects, concatenate/dedupe arrays, replace scalars;
//! - `mcpServers`: merge by server name, replacing a complete server on conflict;
//! - `env`: merge by variable name; process environment wins over file values.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use nonoclaw_api::{
    ApiFormat, Client, ClientConfig, ClientFactory, ClientPurpose, ThinkingConfig, DEFAULT_BASE_URL,
};
use nonoclaw_core::{display_path, PermissionMode, RunEvent, TechnicalStatus};
use nonoclaw_tools::McpServerConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agents::AgentProfile;
use crate::budget::{ContextBudget, ContextBudgetSettings, TokenMode};
use crate::EngineOptions;

pub const DEFAULT_MODEL: &str = "claude-sonnet-4-5-20250929";
pub const DEFAULT_MAX_TURNS: u32 = 99_999;
pub const DEFAULT_MAX_TOKENS: u32 = 8192;
// Used only when the provider does not report a context window. Providers
// with a known window derive a safer limit from that window below.
pub const DEFAULT_COMPACT_THRESHOLD: usize = 150_000;
pub const COMPACT_SAFETY_MARGIN: usize = 2048;

/// An explicit threshold may tighten but never consume the response reserve.
pub fn compact_limit(window: Option<usize>, output: u32, requested: Option<usize>) -> usize {
    let safe = window.map(|w| {
        w.saturating_sub(output as usize)
            .saturating_sub(COMPACT_SAFETY_MARGIN)
            .max(1)
    });
    match (requested.filter(|n| *n > 0), safe) {
        (Some(limit), Some(cap)) => limit.min(cap),
        (limit, cap) => limit.or(cap).unwrap_or(DEFAULT_COMPACT_THRESHOLD),
    }
}

#[test]
fn compact_limit_preserves_headroom_and_tighter_user_limits() {
    assert_eq!(compact_limit(Some(32768), 8192, Some(150000)), 22528);
    assert_eq!(compact_limit(Some(32768), 8192, Some(12000)), 12000);
    assert_eq!(compact_limit(None, 8192, None), 150000);
    assert_eq!(compact_limit(Some(32768), 8192, Some(0)), 22528);
}

/// Shared settings metadata used by diagnostics, the Web Insight reference,
/// and user-facing documentation. Values and credentials are never included.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct ConfigFieldReference {
    pub name: &'static str,
    pub description: &'static str,
}

pub const CONFIG_REFERENCE: &[ConfigFieldReference] = &[
    ConfigFieldReference {
        name: "model",
        description: "Default conversation model name.",
    },
    ConfigFieldReference {
        name: "maxTurns",
        description: "Maximum agent turns per run (default 99,999).",
    },
    ConfigFieldReference {
        name: "maxTokens",
        description: "Maximum model output tokens per turn.",
    },
    ConfigFieldReference {
        name: "autoCompact",
        description: "Enable automatic transcript compaction.",
    },
    ConfigFieldReference {
        name: "autoSelectMcp",
        description: "Narrow advertised MCP tools to a keyword-relevant subset per run.",
    },
    ConfigFieldReference {
        name: "autoSelectMcpTopK",
        description: "Legacy selection limit, ignored by Lean. Use toolAutoSelectTopK to override the profile.",
    },
    ConfigFieldReference {
        name: "toolAutoSelectTopK",
        description: "Maximum additional intent-selected tools. Defaults to 5 in Full, 3 in Ultra and none in Lean.",
    },
    ConfigFieldReference {
        name: "coreTools",
        description: "Tool schemas that remain visible on every model request.",
    },
    ConfigFieldReference {
        name: "mcpNoMatchPolicy",
        description: "MCP fallback when no tool matches: none (default), safe, or all.",
    },
    ConfigFieldReference {
        name: "mcpSafeTools",
        description: "Exact MCP tool names exposed by the safe no-match policy.",
    },
    ConfigFieldReference {
        name: "compactThreshold",
        description: "Estimated-token threshold for automatic compaction.",
    },
    ConfigFieldReference {
        name: "contextWindow",
        description: "Global model context-window size in tokens.",
    },
    ConfigFieldReference {
        name: "thinking",
        description: "Provider thinking configuration.",
    },
    ConfigFieldReference {
        name: "permissions",
        description: "Tool allow/deny rules and defaultMode.",
    },
    ConfigFieldReference {
        name: "hooks",
        description: "Hook configuration merged with discovered hook files.",
    },
    ConfigFieldReference {
        name: "env",
        description: "Environment inputs; existing process values take precedence.",
    },
    ConfigFieldReference {
        name: "mcpServers",
        description: "Named MCP stdio server configurations.",
    },
    ConfigFieldReference {
        name: "models",
        description: "Named model profiles and role assignments.",
    },
    ConfigFieldReference {
        name: "compactModel",
        description: "Model profile used for transcript compaction.",
    },
    ConfigFieldReference {
        name: "compactMaxTokens",
        description: "Cap on the compaction summarizer's output length (tokens). Default 4096.",
    },
    ConfigFieldReference {
        name: "tokenMode",
        description: "Payload preset: standard (default) or ultra. Explicit settings override preset defaults.",
    },
    ConfigFieldReference {
        name: "contextBudget",
        description: "Per-partition token caps for system prompt, schemas, skills, project rules, memory (with independent beads/facts/wiki/index sub-partitions), git, tool results, history, and attachments.",
    },
    ConfigFieldReference {
        name: "promptProfile",
        description: "Prompt profile. Defaults to lean with standard budgets, ultra with ultra budgets. Explicit values take priority.",
    },
    ConfigFieldReference {
        name: "skillDisclosure",
        description: "Skill disclosure: all, index, or search. Lean and Ultra default to search.",
    },
    ConfigFieldReference {
        name: "skillIndexMaxTokens",
        description: "Legacy limit overridden by contextBudget.skillIndexTokens. Standard 2000, Ultra 500.",
    },
    ConfigFieldReference {
        name: "charsPerToken",
        description: "Global token-estimation divisor.",
    },
    ConfigFieldReference {
        name: "executables",
        description: "Explicit Rust, Node.js, and Python executable paths and versions.",
    },
    ConfigFieldReference {
        name: "docModel",
        description: "Document/OCR model name or inline configuration.",
    },
    ConfigFieldReference {
        name: "videoModels",
        description: "Task-based video generation models (e.g. Seedance): [{ name, label, baseUrl, apiKey, default, capabilities }].",
    },
    ConfigFieldReference {
        name: "attachmentConverter",
        description: "Document conversion strategy for file uploads: \"auto\", \"markitdown\", or \"legacy\".",
    },
    ConfigFieldReference {
        name: "providerBilling",
        description: "Provider API balance-check endpoints: { providers: { name: { balanceUrl, apiKey } } }.",
    },
    ConfigFieldReference {
        name: "dreamEnabled",
        description: "Enable the AutoDream idle background memory consolidation run. Default true.",
    },
    ConfigFieldReference {
        name: "dreamIdleMinutes",
        description: "Idle minutes (no client activity) before a dream run may start. Default 10.",
    },
    ConfigFieldReference {
        name: "proxy",
        description: "Outbound proxy URL (e.g. \"http://127.0.0.1:20171\"). May stay set when unused. Exported as HTTP(S)_PROXY/ALL_PROXY only when proxyMode is on, or auto and the proxy host:port accepts a connection. Loopback bypasses via NO_PROXY. Process proxy variables take precedence.",
    },
    ConfigFieldReference {
        name: "proxyMode",
        description: "auto (default when omitted): at process start, probe the proxy host:port and export only if reachable, otherwise direct. on: always export; requests fail if the proxy is down. off: never export. No hot reload.",
    },
    ConfigFieldReference {
        name: "vm",
        description: "Trusted process-wide VM settings (user file or --settings only): { defaultExecution: \"vm\"|\"host\" (default vm — routes tasks to the microVM and prewarms it at serve start), backend: \"firecracker\"|\"qemu\" override, assetsDir, defaultMemMb, defaultCpus, defaultDiskMb }.",
    },
    ConfigFieldReference {
        name: "jev",
        description: "Jev (TypeSafe AI System One) decision-model integration: { apiKey, enabled, baseUrl, model }. Off unless a key is present and enabled.",
    },
    ConfigFieldReference {
        name: "localHistoryRedaction",
        description: "Redact sensitive values (paths, env, keys) in tool inputs/results and thinking when session history is restored to the local UI, in live-streamed run events, and in the persisted session replay file; the browser-side sanitizer follows the same flag. Default true.",
    },
];

pub fn config_reference() -> &'static [ConfigFieldReference] {
    CONFIG_REFERENCE
}

/// A single settings source file's content. Unknown top-level fields are kept
/// in `extra` so they can be diagnosed without discarding otherwise-valid data.
#[derive(schemars::JsonSchema, Clone, Serialize, Deserialize)]
pub struct SettingsFile {
    #[serde(default)]
    pub vm: Option<nonoclaw_tools::vm::VmSettings>,
    pub model: Option<String>,
    #[serde(rename = "maxTurns")]
    pub max_turns: Option<u32>,
    #[serde(rename = "maxTokens")]
    pub max_tokens: Option<u32>,
    #[serde(rename = "autoCompact")]
    pub auto_compact: Option<bool>,
    #[serde(rename = "compactThreshold")]
    pub compact_threshold: Option<usize>,
    /// Narrow advertised MCP tools to a keyword-relevant subset per run.
    /// Defaults to true when unset.
    #[serde(rename = "autoSelectMcp", default)]
    pub auto_select_mcp: Option<bool>,
    /// Legacy fallback for non-Lean modes when toolAutoSelectTopK is absent.
    #[serde(rename = "autoSelectMcpTopK", default)]
    pub auto_select_mcp_top_k: Option<usize>,
    /// Cap on all intent-selected non-core tool schemas.
    #[serde(rename = "toolAutoSelectTopK", default)]
    pub tool_auto_select_top_k: Option<usize>,
    /// Tool schemas that are always advertised. ToolSearch is force-retained.
    #[serde(rename = "coreTools", default)]
    pub core_tools: Option<Vec<String>>,
    /// MCP fallback when relevance selection finds no MCP match.
    #[serde(rename = "mcpNoMatchPolicy", default)]
    pub mcp_no_match_policy: Option<String>,
    /// Exact MCP names allowed by the `safe` fallback.
    #[serde(rename = "mcpSafeTools", default)]
    pub mcp_safe_tools: Option<Vec<String>>,
    /// High-level payload preset: standard (default) or ultra.
    #[serde(rename = "tokenMode", default)]
    pub token_mode: Option<String>,
    /// Per-partition token caps. Partial objects merge across settings layers.
    #[serde(rename = "contextBudget", default)]
    pub context_budget: Option<ContextBudgetSettings>,
    /// System-prompt section profile: full, minimal, ultra, or lean.
    #[serde(rename = "promptProfile", default)]
    pub prompt_profile: Option<String>,
    /// Static skill prompt policy: all (legacy), index (default), or search.
    #[serde(rename = "skillDisclosure", default)]
    pub skill_disclosure: Option<String>,
    /// Hard cap for the static skill index, in estimated tokens.
    #[serde(rename = "skillIndexMaxTokens", default)]
    pub skill_index_max_tokens: Option<usize>,
    #[serde(rename = "contextWindow")]
    pub context_window: Option<usize>,
    pub thinking: Option<Value>,
    pub permissions: Option<PermissionsSection>,
    #[serde(default)]
    pub hooks: Option<Value>,
    #[serde(default)]
    pub env: Option<HashMap<String, String>>,
    #[serde(rename = "mcpServers", default)]
    pub mcp_servers: Option<HashMap<String, McpServerConfig>>,
    #[serde(default)]
    pub models: Option<Vec<ModelProfile>>,
    #[serde(rename = "compactModel", default)]
    pub compact_model: Option<String>,
    /// Cap on the compaction summarizer's output length (tokens). Default
    /// 4096. Increase (e.g. 8192) for long, dense conversations.
    #[serde(rename = "compactMaxTokens", default)]
    pub compact_max_tokens: Option<u32>,
    /// Enable the AutoDream idle background memory consolidation run.
    /// Default true.
    #[serde(rename = "dreamEnabled", default)]
    pub dream_enabled: Option<bool>,
    /// Idle minutes (no client activity) before a dream run may start.
    /// Default 10.
    #[serde(rename = "dreamIdleMinutes", default)]
    pub dream_idle_minutes: Option<u64>,
    /// Redact sensitive values (paths, env, keys) in tool inputs/results
    /// and thinking when session history is restored to the local UI.
    /// Default true.
    #[serde(rename = "localHistoryRedaction", default)]
    pub local_history_redaction: Option<bool>,
    /// Jev (TypeSafe AI System One) decision-model settings. Off unless a
    /// key is present and enabled; powers calibrated classification of run
    /// outcomes (Level-1 reward labels) with the heuristic path as fallback.
    #[serde(default)]
    pub jev: Option<JevSettings>,
    /// Outbound proxy URL (e.g. "http://127.0.0.1:20171"). Kept even when
    /// unused. Exported as HTTP_PROXY/HTTPS_PROXY/ALL_PROXY only when
    /// [`Self::proxy_mode`] resolves to `on`, or to `auto` and the proxy
    /// endpoint accepts a TCP connection. Loopback bypasses via NO_PROXY.
    /// Process proxy variables take precedence. The value may contain
    /// userinfo; startup logs and Insight show host:port only.
    #[serde(default)]
    pub proxy: Option<String>,
    /// `auto` (default when absent), `on`, or `off`. See `proxy`.
    #[serde(rename = "proxyMode", default)]
    pub proxy_mode: Option<String>,
    #[serde(rename = "charsPerToken", default = "default_chars_per_token")]
    pub chars_per_token: usize,
    #[serde(rename = "docModel", default)]
    pub doc_model: Option<DocModelSetting>,
    /// Task-based video generation models (e.g. Seedance). Consumed by the
    /// video module, not the chat registry.
    #[serde(rename = "videoModels", default)]
    pub video_models: Option<Vec<VideoModelProfile>>,
    /// Document conversion strategy for file uploads.
    /// - `"auto"` (default): probe for MarkItDown CLI → use if available,
    ///   fall back to legacy `docModel` OCR otherwise.
    /// - `"markitdown"`: require MarkItDown; uploads fail with a
    ///   configuration error when it's not installed.
    /// - `"legacy"`: always use the `docModel` OCR pipeline, never try
    ///   MarkItDown even if installed.
    #[serde(rename = "attachmentConverter", default)]
    pub attachment_converter: Option<String>,
    #[serde(default)]
    pub executables: Option<ExecutableSettings>,
    #[serde(rename = "providerBilling", default)]
    pub provider_billing: Option<ProviderBilling>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

/// Jev (TypeSafe AI System One) integration settings.
#[derive(schemars::JsonSchema, Debug, Clone, Default, Serialize, Deserialize)]
pub struct JevSettings {
    /// API key from console.typesafe.ai. Absent ⇒ Jev disabled.
    #[serde(rename = "apiKey", default)]
    pub api_key: Option<String>,
    /// Master switch. Default (None) follows the key: enabled when a key is
    /// present. Explicit false keeps the key on file but forces the
    /// heuristic path (e.g. for A/B comparison).
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Override endpoint (enterprise gateway / proxy). Defaults to
    /// https://api.typesafe.ai
    #[serde(rename = "baseUrl", default)]
    pub base_url: Option<String>,
    /// Model alias. Defaults to "jev-latest".
    #[serde(default)]
    pub model: Option<String>,
}

impl JevSettings {
    /// Debug form with the API key redacted.
    fn redacted_debug(&self) -> String {
        format!(
            "JevSettings {{ enabled: {:?}, base_url: {:?}, model: {:?}, api_key: {} }}",
            self.enabled,
            self.base_url,
            self.model,
            if self.api_key.is_some() {
                "[REDACTED]"
            } else {
                "-"
            }
        )
    }

    /// Effective on/off state: explicit flag wins, otherwise a present key
    /// enables the integration.
    pub fn effective_enabled(&self) -> bool {
        self.enabled.unwrap_or_else(|| self.api_key.is_some())
    }
}

#[derive(schemars::JsonSchema, Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExecutableEntrySetting {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(schemars::JsonSchema, Debug, Clone, Default, Serialize, Deserialize)]
pub struct RustExecutableSettings {
    #[serde(default)]
    pub rustc: Option<ExecutableEntrySetting>,
    #[serde(default)]
    pub cargo: Option<ExecutableEntrySetting>,
    #[serde(default)]
    pub rustup: Option<ExecutableEntrySetting>,
}

#[derive(schemars::JsonSchema, Debug, Clone, Default, Serialize, Deserialize)]
pub struct NodeExecutableSettings {
    #[serde(default)]
    pub node: Option<ExecutableEntrySetting>,
    #[serde(default)]
    pub npm: Option<ExecutableEntrySetting>,
    #[serde(default)]
    pub npx: Option<ExecutableEntrySetting>,
    #[serde(default)]
    pub corepack: Option<ExecutableEntrySetting>,
}

#[derive(schemars::JsonSchema, Debug, Clone, Default, Serialize, Deserialize)]
pub struct PythonExecutableSettings {
    #[serde(default)]
    pub python: Option<ExecutableEntrySetting>,
    #[serde(default)]
    pub pip: Option<ExecutableEntrySetting>,
    #[serde(rename = "requireVirtualEnv", default)]
    pub require_virtual_env: Option<bool>,
}

#[derive(schemars::JsonSchema, Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExecutableSettings {
    #[serde(default)]
    pub rust: Option<RustExecutableSettings>,
    #[serde(default)]
    pub node: Option<NodeExecutableSettings>,
    #[serde(default)]
    pub python: Option<PythonExecutableSettings>,
}

impl ExecutableSettings {
    pub fn entries(&self) -> Vec<(&'static str, &ExecutableEntrySetting)> {
        let mut entries = Vec::new();
        if let Some(group) = &self.rust {
            if let Some(entry) = &group.rustc {
                entries.push(("rust.rustc", entry));
            }
            if let Some(entry) = &group.cargo {
                entries.push(("rust.cargo", entry));
            }
            if let Some(entry) = &group.rustup {
                entries.push(("rust.rustup", entry));
            }
        }
        if let Some(group) = &self.node {
            if let Some(entry) = &group.node {
                entries.push(("node.node", entry));
            }
            if let Some(entry) = &group.npm {
                entries.push(("node.npm", entry));
            }
            if let Some(entry) = &group.npx {
                entries.push(("node.npx", entry));
            }
            if let Some(entry) = &group.corepack {
                entries.push(("node.corepack", entry));
            }
        }
        if let Some(group) = &self.python {
            if let Some(entry) = &group.python {
                entries.push(("python.python", entry));
            }
            if let Some(entry) = &group.pip {
                entries.push(("python.pip", entry));
            }
        }
        entries
    }
}

impl fmt::Debug for SettingsFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SettingsFile")
            .field("model", &self.model)
            .field("max_turns", &self.max_turns)
            .field("max_tokens", &self.max_tokens)
            .field("auto_compact", &self.auto_compact)
            .field("compact_threshold", &self.compact_threshold)
            .field("auto_select_mcp", &self.auto_select_mcp)
            .field("auto_select_mcp_top_k", &self.auto_select_mcp_top_k)
            .field("tool_auto_select_top_k", &self.tool_auto_select_top_k)
            .field("core_tools", &self.core_tools)
            .field("mcp_no_match_policy", &self.mcp_no_match_policy)
            .field("mcp_safe_tools", &self.mcp_safe_tools)
            .field("token_mode", &self.token_mode)
            .field("context_budget", &self.context_budget)
            .field("prompt_profile", &self.prompt_profile)
            .field("skill_disclosure", &self.skill_disclosure)
            .field("skill_index_max_tokens", &self.skill_index_max_tokens)
            .field("context_window", &self.context_window)
            .field("thinking", &self.thinking.as_ref().map(|_| "[configured]"))
            .field("permissions", &self.permissions)
            .field("hooks", &self.hooks.as_ref().map(|_| "[configured]"))
            .field(
                "env_keys",
                &self
                    .env
                    .as_ref()
                    .map(|values| values.keys().collect::<Vec<_>>()),
            )
            .field(
                "mcp_server_names",
                &self
                    .mcp_servers
                    .as_ref()
                    .map(|values| values.keys().collect::<Vec<_>>()),
            )
            .field(
                "model_names",
                &self.models.as_ref().map(|models| {
                    models
                        .iter()
                        .map(|model| model.name.as_str())
                        .collect::<Vec<_>>()
                }),
            )
            .field("compact_model", &self.compact_model)
            .field("jev", &self.jev.as_ref().map(|j| j.redacted_debug()))
            .field("proxy_mode", &self.proxy_mode)
            .field("chars_per_token", &self.chars_per_token)
            .field(
                "doc_model",
                &self.doc_model.as_ref().map(|_| "[configured]"),
            )
            .field(
                "executables",
                &self.executables.as_ref().map(|_| "[configured]"),
            )
            .field(
                "provider_billing",
                &self
                    .provider_billing
                    .as_ref()
                    .map(|b| b.providers.as_ref().map(|p| p.keys().collect::<Vec<_>>())),
            )
            .finish()
    }
}

impl Default for SettingsFile {
    fn default() -> Self {
        Self {
            vm: None,
            model: None,
            max_turns: None,
            max_tokens: None,
            auto_compact: None,
            compact_threshold: None,
            auto_select_mcp: None,
            auto_select_mcp_top_k: None,
            tool_auto_select_top_k: None,
            core_tools: None,
            mcp_no_match_policy: None,
            mcp_safe_tools: None,
            token_mode: None,
            context_budget: None,
            prompt_profile: None,
            skill_disclosure: None,
            skill_index_max_tokens: None,
            context_window: None,
            thinking: None,
            permissions: None,
            hooks: None,
            env: None,
            mcp_servers: None,
            models: None,
            compact_model: None,
            compact_max_tokens: None,
            dream_enabled: None,
            dream_idle_minutes: None,
            local_history_redaction: None,
            jev: None,
            proxy: None,
            proxy_mode: None,
            chars_per_token: default_chars_per_token(),
            doc_model: None,
            video_models: None,
            attachment_converter: None,
            executables: None,
            provider_billing: None,
            extra: HashMap::new(),
        }
    }
}

#[derive(schemars::JsonSchema, Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DocModelSetting {
    Full(DocModelConfig),
    Name(String),
}

pub use nonoclaw_tools::builtin::video_generate::VideoModelProfile;

#[derive(schemars::JsonSchema, Clone, Serialize, Deserialize)]
pub struct ModelProfile {
    pub name: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    #[serde(rename = "apiKey")]
    pub api_key: String,
    #[serde(default)]
    pub default: bool,
    #[serde(default, deserialize_with = "deserialize_roles")]
    pub role: Vec<String>,
    #[serde(rename = "contextWindow", default)]
    pub context_window: Option<usize>,
    #[serde(rename = "maxTokens", default)]
    pub max_tokens: Option<u32>,
    #[serde(rename = "charsPerToken", default)]
    pub chars_per_token: Option<usize>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(rename = "apiFormat", default)]
    pub api_format: Option<String>,
    /// Explicit billing provider key (from `providerBilling.providers`) for
    /// balance display. Overrides `base_url` inference.
    #[serde(rename = "billingProvider", default)]
    pub billing_provider: Option<String>,
    /// Reasoning-effort levels this model accepts, in UI display order
    /// (e.g. `["low", "medium", "high", "max"]`). Provider-specific —
    /// the same `apiFormat` serves models with different dials, so the
    /// user declares it per model. `None`/empty hides the effort picker.
    #[serde(rename = "reasoningEfforts", default)]
    pub reasoning_efforts: Option<Vec<String>>,
}

impl fmt::Debug for ModelProfile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ModelProfile")
            .field("name", &self.name)
            .field("label", &self.label)
            .field("base_url", &self.base_url)
            .field("api_key", &"[REDACTED]")
            .field("default", &self.default)
            .field("role", &self.role)
            .field("context_window", &self.context_window)
            .field("max_tokens", &self.max_tokens)
            .field("chars_per_token", &self.chars_per_token)
            .field("profile", &self.profile)
            .field("api_format", &self.api_format)
            .field("billing_provider", &self.billing_provider)
            .field("reasoning_efforts", &self.reasoning_efforts)
            .finish()
    }
}

fn parse_model_api_format(value: &str) -> Option<ApiFormat> {
    let normalized = value
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect::<String>();
    match normalized.as_str() {
        "anthropic" | "anthropiccompatible" => Some(ApiFormat::Anthropic),
        "openai" | "openaicompatible" => Some(ApiFormat::OpenAI),
        "responses" | "openairesponses" => Some(ApiFormat::Responses),
        "gemini" | "google" | "googleai" => Some(ApiFormat::Gemini),
        _ => None,
    }
}

impl ModelProfile {
    pub fn api_format(&self) -> ApiFormat {
        self.api_format
            .as_deref()
            .and_then(parse_model_api_format)
            .unwrap_or(ApiFormat::Anthropic)
    }

    pub fn is_conversation_model(&self) -> bool {
        self.role.is_empty() || self.role.iter().any(|role| role == "main")
    }

    pub fn has_role(&self, role: &str) -> bool {
        self.role.iter().any(|candidate| candidate == role)
    }

    pub fn infer_doc_provider(&self) -> &str {
        let name = self.name.to_lowercase();
        if name.contains("baidu") && (name.contains("unlimited") || name.contains("ocr")) {
            "baidu_unlimited"
        } else if name.contains("mistral") {
            "mistral_ocr"
        } else if name.contains("deepseek") && name.contains("ocr") {
            "deepseek_ocr"
        } else if name.contains("gemini") {
            "gemini"
        } else {
            "generic_vision"
        }
    }
}

fn deserialize_roles<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    use serde::de;
    struct RoleVisitor;
    impl<'de> de::Visitor<'de> for RoleVisitor {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a string or array of strings")
        }
        fn visit_str<E: de::Error>(self, value: &str) -> Result<Vec<String>, E> {
            Ok(vec![value.to_string()])
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<String>, A::Error> {
            let mut values = Vec::new();
            while let Some(value) = seq.next_element::<String>()? {
                values.push(value);
            }
            Ok(values)
        }
    }
    d.deserialize_any(RoleVisitor)
}

#[derive(schemars::JsonSchema, Clone, Serialize, Deserialize)]
pub struct DocModelConfig {
    pub provider: String,
    pub model: String,
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    #[serde(rename = "apiKey")]
    pub api_key: String,
    /// Optional second credential. Required by `baidu_unlimited` (Baidu
    /// Cloud Unlimited-OCR) which authenticates with an API Key + Secret Key
    /// pair via OAuth client_credentials. Ignored by other providers.
    #[serde(rename = "apiSecret", default)]
    pub api_secret: Option<String>,
}

impl fmt::Debug for DocModelConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DocModelConfig")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .finish()
    }
}

impl DocModelConfig {
    /// Compatibility helper. Canonical callers use `ResolvedConfig::doc_model`
    /// so environment references are resolved from the captured input snapshot.
    pub fn resolved_api_key(&self) -> String {
        resolve_process_env_ref(&self.api_key)
    }

    /// Resolve the optional secret key (environment references supported).
    pub fn resolved_api_secret(&self) -> Option<String> {
        self.api_secret
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(resolve_process_env_ref)
    }

    pub fn is_enabled(&self) -> bool {
        if self.provider.is_empty() || self.provider == "none" || self.base_url.is_empty() {
            return false;
        }
        // Baidu Cloud Unlimited-OCR needs both keys for OAuth.
        if self.provider == "baidu_unlimited" {
            return !self.api_key.is_empty() && self.resolved_api_secret().is_some();
        }
        !self.api_key.is_empty()
    }
}

/// Configuration for querying API balances from LLM providers.
/// Each entry maps a provider key to its balance-check endpoint + credentials.
#[derive(schemars::JsonSchema, Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderBilling {
    /// Named provider billing entries (e.g. "kimi", "deepseek", "glm", "jiekou").
    pub providers: Option<HashMap<String, ProviderBillingEntry>>,
}

#[derive(schemars::JsonSchema, Debug, Clone, Serialize, Deserialize)]
pub struct ProviderBillingEntry {
    /// URL for the provider's balance/usage query endpoint.
    #[serde(rename = "balanceUrl")]
    pub balance_url: String,
    /// API key (or `$ENV_VAR` reference).
    #[serde(rename = "apiKey")]
    pub api_key: String,
}

/// Result of a single provider balance query. Safe to display in the UI
/// (no secrets, no raw API responses).
#[derive(Debug, Clone, Serialize)]
pub struct ProviderBalance {
    /// Provider key from settings (e.g. "kimi", "deepseek").
    pub provider: String,
    /// Human-readable balance summary, e.g. "¥123.45" or "CNY 50.00".
    pub summary: String,
    /// Whether the query succeeded.
    pub ok: bool,
    /// Error message when `ok` is false.
    pub error: Option<String>,
}

#[derive(schemars::JsonSchema, Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermissionsSection {
    #[serde(default)]
    pub allow: Option<Vec<String>>,
    #[serde(default)]
    pub deny: Option<Vec<String>>,
    #[serde(rename = "defaultMode")]
    pub default_mode: Option<String>,
}

impl SettingsFile {
    pub fn resolved_doc_model(&self) -> Option<&DocModelConfig> {
        match &self.doc_model {
            Some(DocModelSetting::Full(config)) => Some(config),
            _ => None,
        }
    }

    pub fn conversation_models(&self) -> Vec<ModelProfile> {
        self.models
            .as_ref()
            .map(|models| {
                models
                    .iter()
                    .filter(|model| model.is_conversation_model())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn all_models(&self) -> Vec<ModelProfile> {
        self.models.clone().unwrap_or_default()
    }
}

fn default_chars_per_token() -> usize {
    4
}

fn resolve_process_env_ref(raw: &str) -> String {
    raw.strip_prefix('$')
        .and_then(|name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()))
        .unwrap_or_else(|| raw.to_string())
}

/// The origin of a resolved configuration value. Paths identify the exact
/// source without including any source value (and therefore no secret).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConfigSource {
    BuiltIn,
    User { path: PathBuf },
    Project { path: PathBuf },
    Local { path: PathBuf },
    ExplicitSettings { path: PathBuf },
    StandaloneMcp { path: PathBuf },
    ExplicitMcp { path: PathBuf },
    Environment { variable: String },
    CommandLine { field: String },
    RemoteRequest { field: String },
    WebRequest { field: String },
    WebSession { field: String },
}

impl ConfigSource {
    pub fn label(&self) -> String {
        match self {
            Self::BuiltIn => "built-in default".into(),
            Self::User { path } => format!("user {}", display_path(path)),
            Self::Project { path } => format!("project {}", display_path(path)),
            Self::Local { path } => format!("local {}", display_path(path)),
            Self::ExplicitSettings { path } => format!("--settings {}", display_path(path)),
            Self::StandaloneMcp { path } => format!("project MCP {}", display_path(path)),
            Self::ExplicitMcp { path } => format!("--mcp-config {}", display_path(path)),
            Self::Environment { variable } => format!("environment ${variable}"),
            Self::CommandLine { field } => format!("CLI {field}"),
            Self::RemoteRequest { field } => format!("remote request {field}"),
            Self::WebRequest { field } => format!("Web request {field}"),
            Self::WebSession { field } => format!("Web session {field}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Info,
    Warning,
    Error,
}

/// Safe-to-display diagnostic. It contains names and paths but never resolved
/// environment values, API keys, or complete configuration payloads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigDiagnostic {
    pub severity: DiagnosticSeverity,
    pub code: String,
    pub message: String,
    pub field: Option<String>,
    pub source: Option<ConfigSource>,
    pub related_source: Option<ConfigSource>,
    pub suggestion: String,
}

impl ConfigDiagnostic {
    fn warning(
        code: &str,
        message: impl Into<String>,
        field: impl Into<Option<String>>,
        source: impl Into<Option<ConfigSource>>,
        suggestion: impl Into<String>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            code: code.into(),
            message: message.into(),
            field: field.into(),
            source: source.into(),
            related_source: None,
            suggestion: suggestion.into(),
        }
    }

    fn error(
        code: &str,
        message: impl Into<String>,
        field: impl Into<Option<String>>,
        source: impl Into<Option<ConfigSource>>,
        suggestion: impl Into<String>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Error,
            code: code.into(),
            message: message.into(),
            field: field.into(),
            source: source.into(),
            related_source: None,
            suggestion: suggestion.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved<T> {
    pub value: T,
    pub source: ConfigSource,
}

/// A parsed layer plus exact JSON field presence. Presence is tracked
/// separately because serde defaults cannot distinguish an absent field from
/// an explicitly configured default such as `charsPerToken: 4`.
#[derive(Debug, Clone)]
pub struct ConfigLayer {
    pub source: ConfigSource,
    pub settings: SettingsFile,
    present_fields: BTreeSet<String>,
}

impl ConfigLayer {
    pub fn from_json(source: ConfigSource, value: Value) -> Result<Self, serde_json::Error> {
        let present_fields = collect_present_fields(&value);
        let settings = serde_json::from_value(value)?;
        Ok(Self {
            source,
            settings,
            present_fields,
        })
    }

    fn has(&self, field: &str) -> bool {
        self.present_fields.contains(field)
    }
}

/// Captured environment is an explicit merge input rather than hidden process
/// state. It is intentionally not serializable to prevent accidental exposure.
#[derive(Clone, Default)]
pub struct ConfigEnvironment {
    values: HashMap<String, String>,
}

impl fmt::Debug for ConfigEnvironment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut keys = self.values.keys().collect::<Vec<_>>();
        keys.sort();
        formatter
            .debug_struct("ConfigEnvironment")
            .field("keys", &keys)
            .field("values", &"[REDACTED]")
            .finish()
    }
}

impl ConfigEnvironment {
    pub fn capture() -> Self {
        Self {
            values: std::env::vars_os()
                .filter_map(|(key, value)| decode_env_pair(key, value))
                .collect(),
        }
    }

    pub fn from_values(values: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            values: values.into_iter().collect(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }
}

/// Convert one process-env pair to UTF-8 config values. Non-UTF-8 *names* are
/// dropped (config lookup is by UTF-8 key); non-UTF-8 *values* are lossily
/// decoded so `$VAR` references still resolve instead of silently staying as
/// the literal `$VAR` string.
fn decode_env_pair(key: std::ffi::OsString, value: std::ffi::OsString) -> Option<(String, String)> {
    let key = key.into_string().ok()?;
    let value = value.to_string_lossy().into_owned();
    Some((key, value))
}

#[derive(Debug, Clone)]
pub struct ResolvedMcpServer {
    pub name: String,
    pub config: McpServerConfig,
    pub source: ConfigSource,
}

/// Backward-compatible name for the factory's redacted client input.
pub type ResolvedClientConfig = ClientConfig;

#[derive(Clone)]
pub struct ResolvedConfig {
    settings: SettingsFile,
    environment: ConfigEnvironment,
    cwd: PathBuf,
    settings_path: Option<PathBuf>,
    explicit_mcp_path: Option<PathBuf>,
    pub active_model: Resolved<String>,
    pub mcp_servers: Vec<ResolvedMcpServer>,
    pub diagnostics: Vec<ConfigDiagnostic>,
    /// Field path -> all contributing sources. Scalars contain only the final
    /// source; merged arrays/objects retain every contributing source.
    pub field_sources: BTreeMap<String, Vec<ConfigSource>>,
    agent_profiles: HashMap<String, AgentProfile>,
    client_factory: Arc<ClientFactory>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HarnessMode {
    Lean,
    Ultra,
    Full,
}

impl HarnessMode {
    fn resolve(self) -> (TokenMode, crate::prompt::PromptProfile) {
        use crate::prompt::PromptProfile;
        match self {
            Self::Lean => (TokenMode::Standard, PromptProfile::Lean),
            Self::Ultra => (TokenMode::Ultra, PromptProfile::Ultra),
            Self::Full => (TokenMode::Standard, PromptProfile::Full),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RunConfigOverrides {
    pub harness_mode: Option<HarnessMode>,
    pub source: ConfigSource,
    pub model: Option<String>,
    pub max_turns: Option<u32>,
    pub max_tokens: Option<u32>,
    pub context_window: Option<usize>,
    pub compact_threshold: Option<usize>,
    pub auto_compact: Option<bool>,
    pub max_budget_usd: Option<f64>,
    pub wall_time_limit_seconds: Option<u64>,
    pub permission_mode: Option<PermissionMode>,
    pub allowed_tools: Option<Vec<String>>,
    pub disallowed_tools: Option<Vec<String>>,
    pub append_system_prompt: Option<String>,
    pub add_dirs: Vec<PathBuf>,
    pub arguments: Option<String>,
    /// User-selected reasoning effort for the active model. Validated against
    /// `ModelProfile.reasoning_efforts`; an undeclared level falls back to the
    /// model default (`None`) with a warning instead of a provider 400.
    pub reasoning_effort: Option<String>,
    pub is_non_interactive: bool,
}

impl Default for RunConfigOverrides {
    fn default() -> Self {
        Self {
            source: ConfigSource::BuiltIn,
            harness_mode: None,
            model: None,
            max_turns: None,
            max_tokens: None,
            context_window: None,
            compact_threshold: None,
            auto_compact: None,
            max_budget_usd: None,
            wall_time_limit_seconds: None,
            permission_mode: None,
            reasoning_effort: None,
            allowed_tools: None,
            disallowed_tools: None,
            append_system_prompt: None,
            add_dirs: Vec::new(),
            arguments: None,
            is_non_interactive: true,
        }
    }
}

#[derive(Clone)]
pub struct ResolvedRunConfig {
    pub options: EngineOptions,
    pub field_sources: BTreeMap<String, Vec<ConfigSource>>,
}

impl fmt::Debug for ResolvedConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResolvedConfig")
            .field("cwd", &self.cwd)
            .field("active_model", &self.active_model.value)
            .field(
                "models",
                &self
                    .all_models()
                    .iter()
                    .map(|model| model.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field(
                "mcp_servers",
                &self
                    .mcp_servers
                    .iter()
                    .map(|server| server.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("diagnostics", &self.diagnostics)
            .field("environment", &self.environment)
            .finish_non_exhaustive()
    }
}

impl ResolvedConfig {
    pub fn settings(&self) -> &SettingsFile {
        &self.settings
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn executable_settings(&self) -> Option<&ExecutableSettings> {
        self.settings.executables.as_ref()
    }

    pub fn executable_source_label(&self, field: &str) -> String {
        self.source_for(field)
            .last()
            .map(ConfigSource::label)
            .unwrap_or_else(|| "PATH discovery".into())
    }

    pub fn executable_fingerprint(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        serde_json::to_string(&self.settings.executables)
            .unwrap_or_default()
            .hash(&mut hasher);
        self.cwd.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }

    pub fn all_models(&self) -> &[ModelProfile] {
        self.settings.models.as_deref().unwrap_or_default()
    }

    pub fn conversation_models(&self) -> Vec<ModelProfile> {
        self.settings.conversation_models()
    }

    pub fn source_for(&self, field: &str) -> &[ConfigSource] {
        self.field_sources
            .get(field)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn environment_value(&self, key: &str) -> Option<&str> {
        self.environment.get(key)
    }

    pub fn mcp_configs(&self) -> Vec<(String, McpServerConfig)> {
        self.mcp_servers
            .iter()
            .map(|server| (server.name.clone(), server.config.clone()))
            .collect()
    }

    pub fn mcp_source_labels(&self) -> HashMap<String, String> {
        self.mcp_servers
            .iter()
            .map(|server| (server.name.clone(), server.source.label()))
            .collect()
    }

    pub fn compact_model(&self) -> Option<&str> {
        self.settings.compact_model.as_deref().filter(|name| {
            self.all_models()
                .iter()
                .any(|profile| profile.name == *name)
        })
    }

    pub fn doc_model(&self) -> Option<DocModelConfig> {
        let config = match &self.settings.doc_model {
            Some(DocModelSetting::Full(config)) => config.clone(),
            setting => {
                let profile = self.all_models().iter().find(|profile| {
                    if let Some(DocModelSetting::Name(name)) = setting {
                        &profile.name == name
                    } else {
                        profile.has_role("doc")
                    }
                })?;
                DocModelConfig {
                    provider: profile.infer_doc_provider().into(),
                    model: profile.name.clone(),
                    base_url: profile.base_url.clone(),
                    api_key: profile.api_key.clone(),
                    api_secret: None,
                }
            }
        };
        Some(DocModelConfig {
            provider: config.provider,
            model: config.model,
            base_url: self.resolve_reference(&config.base_url),
            api_key: self.resolve_reference(&config.api_key),
            api_secret: config
                .api_secret
                .as_deref()
                .map(|v| self.resolve_reference(v)),
        })
    }

    /// Document conversion strategy. `"auto"` (unset or explicit) probes for
    /// MarkItDown and falls back to `docModel`; `"markitdown"` requires it;
    /// `"legacy"` uses `docModel` exclusively.
    pub fn attachment_converter(&self) -> &str {
        self.settings
            .attachment_converter
            .as_deref()
            .filter(|v| !v.is_empty())
            .unwrap_or("auto")
    }

    /// Resolved provider billing entries with environment references expanded.
    pub fn provider_billing_entries(&self) -> Vec<(String, ProviderBillingEntry)> {
        let Some(billing) = &self.settings.provider_billing else {
            return vec![];
        };
        let Some(providers) = &billing.providers else {
            return vec![];
        };
        providers
            .iter()
            .map(|(name, entry)| {
                (
                    name.clone(),
                    ProviderBillingEntry {
                        balance_url: self.resolve_reference(&entry.balance_url),
                        api_key: self.resolve_reference(&entry.api_key),
                    },
                )
            })
            .collect()
    }

    /// Resolved video generation model profiles (task-based APIs, not chat).
    /// API keys have `$ENV` references expanded; empty result = module off.
    pub fn video_models(&self) -> Vec<VideoModelProfile> {
        self.settings
            .video_models
            .as_ref()
            .map(|profiles| {
                profiles
                    .iter()
                    .map(|profile| VideoModelProfile {
                        name: profile.name.clone(),
                        label: profile.label.clone(),
                        base_url: self.resolve_reference(&profile.base_url),
                        api_key: self.resolve_reference(&profile.api_key),
                        default: profile.default,
                        capabilities: profile.capabilities.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Resolved Jev settings when the integration is effectively enabled
    /// (key present and not explicitly disabled). Returns a ready-to-use
    /// `(base_url, api_key, model)` triple.
    pub fn jev_enabled_config(&self) -> Option<(String, String, String)> {
        let jev = self.settings.jev.as_ref()?;
        if !jev.effective_enabled() {
            return None;
        }
        let api_key = self.resolve_reference(jev.api_key.as_deref()?);
        if api_key.is_empty() {
            return None;
        }
        Some((
            jev.base_url
                .clone()
                .unwrap_or_else(|| "https://api.typesafe.ai".to_string()),
            api_key,
            jev.model
                .clone()
                .unwrap_or_else(|| "jev-latest".to_string()),
        ))
    }

    pub fn client_config(&self, model: Option<&str>) -> ResolvedClientConfig {
        let model = model.unwrap_or(&self.active_model.value).to_string();
        if let Some(profile) = self
            .all_models()
            .iter()
            .find(|profile| profile.name == model)
        {
            return ResolvedClientConfig {
                model,
                base_url: self.resolve_reference(&profile.base_url),
                api_key: nonempty(self.resolve_reference(&profile.api_key)),
                auth_token: None,
                api_format: profile.api_format(),
            };
        }
        ResolvedClientConfig {
            model,
            base_url: self
                .environment
                .get("ANTHROPIC_BASE_URL")
                .unwrap_or(DEFAULT_BASE_URL)
                .to_string(),
            api_key: self
                .environment
                .get("ANTHROPIC_API_KEY")
                .map(ToOwned::to_owned),
            auth_token: self
                .environment
                .get("ANTHROPIC_AUTH_TOKEN")
                .map(ToOwned::to_owned),
            api_format: ApiFormat::Anthropic,
        }
    }

    pub fn model_for(&self, purpose: ClientPurpose, requested_model: Option<&str>) -> String {
        let fallback = requested_model.unwrap_or(&self.active_model.value);
        match purpose {
            ClientPurpose::Conversation => fallback.to_string(),
            ClientPurpose::Compact => self
                .compact_model()
                .map(ToOwned::to_owned)
                .or_else(|| {
                    self.all_models()
                        .iter()
                        .find(|profile| profile.has_role("compact"))
                        .map(|profile| profile.name.clone())
                })
                .unwrap_or_else(|| fallback.to_string()),
            ClientPurpose::Subagent => self
                .all_models()
                .iter()
                .find(|profile| profile.has_role("subagent"))
                .map(|profile| profile.name.clone())
                .unwrap_or_else(|| fallback.to_string()),
            ClientPurpose::Document => self
                .doc_model()
                .map(|config| config.model)
                .or_else(|| {
                    self.all_models()
                        .iter()
                        .find(|profile| profile.has_role("doc"))
                        .map(|profile| profile.name.clone())
                })
                .unwrap_or_else(|| fallback.to_string()),
        }
    }

    pub fn client_for(
        &self,
        purpose: ClientPurpose,
        requested_model: Option<&str>,
    ) -> nonoclaw_core::Result<Arc<Client>> {
        if purpose == ClientPurpose::Document {
            if let Some(document) = self.doc_model() {
                let api_format = self
                    .all_models()
                    .iter()
                    .find(|profile| profile.name == document.model)
                    .map(ModelProfile::api_format)
                    .unwrap_or_else(|| match document.provider.as_str() {
                        "deepseek_ocr" | "generic_vision" | "gemini" => ApiFormat::OpenAI,
                        _ => ApiFormat::Anthropic,
                    });
                return self.client_factory.client(
                    purpose,
                    ClientConfig {
                        model: document.model,
                        base_url: document.base_url,
                        api_key: nonempty(document.api_key),
                        auth_token: None,
                        api_format,
                    },
                );
            }
        }
        let model = self.model_for(purpose, requested_model);
        self.client_factory
            .client(purpose, self.client_config(Some(&model)))
    }

    pub fn client_factory(&self) -> Arc<ClientFactory> {
        Arc::clone(&self.client_factory)
    }

    pub fn model_budget(&self, model: &str) -> (Option<usize>, usize) {
        let profile = self
            .all_models()
            .iter()
            .find(|profile| profile.name == model);
        let max_tokens = profile
            .and_then(|profile| profile.max_tokens)
            .or(self.settings.max_tokens)
            .unwrap_or(DEFAULT_MAX_TOKENS);
        let context_window = profile
            .and_then(|profile| profile.context_window)
            .or(self.settings.context_window);
        let threshold = compact_limit(context_window, max_tokens, self.settings.compact_threshold);
        (context_window, threshold)
    }

    pub fn configured_profile(&self) -> (TokenMode, crate::prompt::PromptProfile) {
        let mode = self
            .settings
            .token_mode
            .as_deref()
            .map(TokenMode::parse)
            .unwrap_or_default();
        (mode, configured_prompt(&self.settings, mode))
    }

    /// Derive all run modes from one resolved snapshot. Runtime-only handles
    /// (permission/question resolvers, skills, background registry) are attached
    /// by adapters after this call and do not re-parse configuration.
    pub fn resolve_run(&self, overrides: RunConfigOverrides) -> ResolvedRunConfig {
        let mut sources = self.field_sources.clone();
        let model = overrides
            .model
            .clone()
            .unwrap_or_else(|| self.active_model.value.clone());
        if overrides.model.is_some() {
            set_scalar_source(&mut sources, "model", overrides.source.clone());
        }
        let profile = self
            .all_models()
            .iter()
            .find(|profile| profile.name == model);
        let max_tokens = overrides
            .max_tokens
            .or_else(|| profile.and_then(|profile| profile.max_tokens))
            .or(self.settings.max_tokens)
            .unwrap_or(DEFAULT_MAX_TOKENS);
        if overrides.max_tokens.is_some() {
            set_scalar_source(&mut sources, "maxTokens", overrides.source.clone());
        } else if profile.and_then(|profile| profile.max_tokens).is_some() {
            copy_source(
                &mut sources,
                &format!("models.{model}.maxTokens"),
                "maxTokens",
            );
        }
        let context_window = overrides
            .context_window
            .or_else(|| profile.and_then(|profile| profile.context_window))
            .or(self.settings.context_window);
        if overrides.context_window.is_some() {
            set_scalar_source(&mut sources, "contextWindow", overrides.source.clone());
        } else if profile.and_then(|profile| profile.context_window).is_some() {
            copy_source(
                &mut sources,
                &format!("models.{model}.contextWindow"),
                "contextWindow",
            );
        }
        let compact_threshold_tokens = compact_limit(
            context_window,
            max_tokens,
            overrides
                .compact_threshold
                .or(self.settings.compact_threshold),
        );
        if overrides.compact_threshold.is_some() {
            set_scalar_source(&mut sources, "compactThreshold", overrides.source.clone());
        } else if self.settings.compact_threshold.is_none() && context_window.is_some() {
            copy_source(&mut sources, "contextWindow", "compactThreshold");
        }
        let chars_per_token = profile
            .and_then(|profile| profile.chars_per_token)
            .unwrap_or(self.settings.chars_per_token)
            .max(1);
        if profile
            .and_then(|profile| profile.chars_per_token)
            .is_some()
        {
            copy_source(
                &mut sources,
                &format!("models.{model}.charsPerToken"),
                "charsPerToken",
            );
        }
        let permission_mode = overrides.permission_mode.unwrap_or_else(|| {
            self.settings
                .permissions
                .as_ref()
                .and_then(|permissions| permissions.default_mode.as_deref())
                .and_then(PermissionMode::from_kebab)
                .unwrap_or_default()
        });
        if overrides.permission_mode.is_some() {
            set_scalar_source(
                &mut sources,
                "permissions.defaultMode",
                overrides.source.clone(),
            );
        }
        let configured_allow = self
            .settings
            .permissions
            .as_ref()
            .and_then(|permissions| permissions.allow.clone())
            .unwrap_or_default();
        let configured_deny = self
            .settings
            .permissions
            .as_ref()
            .and_then(|permissions| permissions.deny.clone())
            .unwrap_or_default();
        let allowed_tools = overrides.allowed_tools.clone().unwrap_or(configured_allow);
        let disallowed_tools = overrides
            .disallowed_tools
            .clone()
            .unwrap_or(configured_deny);
        if overrides.allowed_tools.is_some() {
            set_scalar_source(&mut sources, "permissions.allow", overrides.source.clone());
        }
        if overrides.disallowed_tools.is_some() {
            set_scalar_source(&mut sources, "permissions.deny", overrides.source.clone());
        }
        if overrides.append_system_prompt.is_some() {
            set_scalar_source(&mut sources, "appendSystemPrompt", overrides.source.clone());
        }
        if !overrides.add_dirs.is_empty() {
            set_scalar_source(&mut sources, "addDirs", overrides.source.clone());
        }
        if overrides.arguments.is_some() {
            set_scalar_source(&mut sources, "arguments", overrides.source.clone());
        }
        let thinking = self.settings.thinking.as_ref().and_then(parse_thinking);
        let reasoning_effort = match overrides.reasoning_effort {
            Some(effort) => {
                let allowed = profile.and_then(|profile| profile.reasoning_efforts.as_ref());
                let accepted = allowed.is_some_and(|levels| levels.contains(&effort));
                if accepted {
                    set_scalar_source(&mut sources, "reasoningEffort", overrides.source.clone());
                    Some(effort)
                } else {
                    tracing::warn!(
                        "reasoning effort {effort:?} is not declared for model {model}; \
                         using the model default"
                    );
                    None
                }
            }
            None => None,
        };
        let (token_mode, prompt_profile) = overrides
            .harness_mode
            .map(HarnessMode::resolve)
            .unwrap_or_else(|| self.configured_profile());
        let context_budget = ContextBudget::resolve(
            token_mode,
            self.settings.context_budget.as_ref(),
            self.settings.skill_index_max_tokens,
        );
        let (prompt_profile, core_tools, selection_limit, skill_disclosure) =
            profile_options(&self.settings, token_mode, prompt_profile);
        let mut options = EngineOptions {
            model: model.clone(),
            max_tokens,
            permission_mode,
            allowed_tools,
            disallowed_tools,
            auto_select_mcp: self
                .settings
                .auto_select_mcp
                .unwrap_or(true),

            video_models: self.video_models().into(),
            tool_auto_select_top_k: selection_limit,
            core_tools,
            mcp_no_match_policy: self
                .settings
                .mcp_no_match_policy
                .as_deref()
                .map(crate::tool_selector::McpNoMatchPolicy::parse)
                .unwrap_or_default(),
            mcp_safe_tools: self.settings.mcp_safe_tools.clone().unwrap_or_default(),
            add_dirs: overrides.add_dirs,
            max_turns: overrides
                .max_turns
                .or(self.settings.max_turns)
                .unwrap_or(DEFAULT_MAX_TURNS),
            finalize_on_max_turns: false,
            append_system_prompt: overrides.append_system_prompt,
            skills_manager: None,
            arguments: overrides.arguments,
            background_registry: None,
            thinking,
            reasoning_effort,
            is_non_interactive: overrides.is_non_interactive,
            permission_resolver: None,
            question_resolver: None,
            auto_compact: overrides
                .auto_compact
                .or(self.settings.auto_compact)
                .unwrap_or(true),
            compact_threshold_tokens,
            compact_model: Some(self.model_for(ClientPurpose::Compact, Some(&model))),
            compact_max_tokens: self
                .settings
                .compact_max_tokens
                .unwrap_or(crate::compact::DEFAULT_MAX_SUMMARY_TOKENS),
            compact_client: self.client_for(ClientPurpose::Compact, Some(&model)).ok(),
            subagent_client: self.client_for(ClientPurpose::Subagent, Some(&model)).ok(),
            subagent_client_factory: {
                let resolved = self.clone();
                Some(Arc::new(
                    move |model: &str| {
                        resolved.client_for(ClientPurpose::Subagent, Some(model))
                    },
                ) as Arc<
                    dyn Fn(&str) -> nonoclaw_core::Result<Arc<Client>> + Send + Sync,
                >)
            },
            chars_per_token,
            context_window,
            max_budget_usd: overrides.max_budget_usd,
            wall_time_limit_seconds: overrides.wall_time_limit_seconds,
            environment: None,
            token_mode,
            context_budget,
            prompt_profile,
            skill_disclosure,
            skill_index_max_tokens: context_budget.skill_index_tokens,
            startup_events: self
                .diagnostics
                .iter()
                .map(|diagnostic| RunEvent::ConfigDiagnostic {
                    severity: format!("{:?}", diagnostic.severity).to_lowercase(),
                    code: diagnostic.code.clone(),
                    field: diagnostic.field.clone(),
                    source: diagnostic.source.as_ref().map(ConfigSource::label),
                    message: diagnostic.message.clone(),
                    suggestion: diagnostic.suggestion.clone(),
                })
                .chain(self.mcp_servers.iter().map(|server| RunEvent::McpDiagnostic {
                    server: server.name.clone(),
                    status: TechnicalStatus::Pending,
                    source: Some(server.source.label()),
                    detail: "MCP server configured; connection is isolated from the core runtime".into(),
                }))
                .collect(),
        };
        if overrides.max_turns.is_some() {
            set_scalar_source(&mut sources, "maxTurns", overrides.source.clone());
        }
        if overrides.auto_compact.is_some() {
            set_scalar_source(&mut sources, "autoCompact", overrides.source.clone());
        }
        if let Some(profile_name) = profile.and_then(|profile| profile.profile.as_deref()) {
            if let Some(agent_profile) = self.agent_profiles.get(profile_name) {
                crate::agents::apply_profile(&mut options, agent_profile);
                let profile_field = format!("models.{model}.profile");
                if agent_profile.system_prompt_append.is_some() {
                    copy_source(&mut sources, &profile_field, "appendSystemPrompt");
                }
                if !agent_profile.tools_allow.is_empty() {
                    copy_source(&mut sources, &profile_field, "permissions.allow");
                }
                if !agent_profile.tools_deny.is_empty() {
                    copy_source(&mut sources, &profile_field, "permissions.deny");
                }
                if agent_profile.permission_mode.is_some() {
                    copy_source(&mut sources, &profile_field, "permissions.defaultMode");
                }
            }
        }
        ResolvedRunConfig {
            options,
            field_sources: sources,
        }
    }

    pub fn reload(&self) -> Self {
        self.reload_for_cwd(&self.cwd)
    }

    /// Resolve the same explicit settings/MCP inputs for a different project.
    /// User-level layers are retained while project/local layers are loaded
    /// from `cwd`, allowing a complete ProjectContext to be prepared before an
    /// atomic workspace switch.
    pub fn reload_for_cwd(&self, cwd: &Path) -> Self {
        load_resolved_config(
            cwd,
            self.settings_path.as_deref(),
            self.explicit_mcp_path.as_deref(),
        )
    }

    pub fn log_diagnostics(&self) {
        for diagnostic in &self.diagnostics {
            let source = diagnostic
                .source
                .as_ref()
                .map(ConfigSource::label)
                .unwrap_or_else(|| "configuration".into());
            match diagnostic.severity {
                DiagnosticSeverity::Info => tracing::info!(
                    code = %diagnostic.code,
                    field = ?diagnostic.field,
                    %source,
                    "{}; {}",
                    diagnostic.message,
                    diagnostic.suggestion
                ),
                DiagnosticSeverity::Warning => tracing::warn!(
                    code = %diagnostic.code,
                    field = ?diagnostic.field,
                    %source,
                    "{}; {}",
                    diagnostic.message,
                    diagnostic.suggestion
                ),
                DiagnosticSeverity::Error => tracing::error!(
                    code = %diagnostic.code,
                    field = ?diagnostic.field,
                    %source,
                    "{}; {}",
                    diagnostic.message,
                    diagnostic.suggestion
                ),
            }
        }
    }

    fn resolve_reference(&self, raw: &str) -> String {
        raw.strip_prefix('$')
            .and_then(|name| self.environment.get(name))
            .unwrap_or(raw)
            .to_string()
    }
}

fn nonempty(value: String) -> Option<String> {
    (!value.is_empty()).then_some(value)
}

fn parse_thinking(value: &Value) -> Option<ThinkingConfig> {
    match value {
        Value::Bool(true) => Some(ThinkingConfig::adaptive()),
        Value::Bool(false) | Value::Null => None,
        Value::Object(obj) => {
            match obj
                .get("type")
                .or_else(|| value.pointer("/type_field/type"))
                .map(Value::as_str)
            {
                Some(Some("adaptive")) if !obj.contains_key("budget_tokens") => {
                    Some(ThinkingConfig::adaptive())
                }
                Some(Some("enabled")) | None => obj
                    .get("budget_tokens")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|n| *n > 0)
                    .map(ThinkingConfig::enabled),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Resolve `$NONOCLAW_HOME` or `~/.nonoclaw`.
pub fn nonoclaw_config_dir() -> Option<PathBuf> {
    nonoclaw_core::nonoclaw_data_dir()
}

pub fn load_user_settings() -> Option<SettingsFile> {
    let path = nonoclaw_config_dir()?.join("settings.json");
    read_settings_file_compat(&path)
}

pub fn load_project_settings(cwd: &Path) -> Option<SettingsFile> {
    read_settings_file_compat(&cwd.join(".nonoclaw/settings.json"))
}

pub fn load_local_settings(cwd: &Path) -> Option<SettingsFile> {
    read_settings_file_compat(&cwd.join(".nonoclaw/settings.local.json"))
}

pub fn load_flag_settings(path: &Path) -> Option<SettingsFile> {
    read_settings_file_compat(path)
}

fn read_settings_file_compat(path: &Path) -> Option<SettingsFile> {
    let mut layers = Vec::new();
    let mut diagnostics = Vec::new();
    load_settings_layer(
        path,
        ConfigSource::ExplicitSettings {
            path: path.to_path_buf(),
        },
        false,
        &mut layers,
        &mut diagnostics,
    );
    layers.pop().map(|layer| layer.settings)
}

/// Compatibility in-place merge. New production callers use
/// [`resolve_layers`], which applies the same rules and records provenance.
pub fn merge_settings(base: &mut SettingsFile, overlay: &SettingsFile) {
    merge_settings_value(base, overlay, None);
}

fn merge_settings_value(
    base: &mut SettingsFile,
    overlay: &SettingsFile,
    presence: Option<&BTreeSet<String>>,
) {
    let present = |field: &str, fallback: bool| {
        presence
            .map(|fields| fields.contains(field))
            .unwrap_or(fallback)
    };
    // Explicit null clears an inherited value. For programmatic overlays
    // without a JSON presence map, only Some values override the base.
    macro_rules! replace_present {
        ($key:literal, $field:ident) => {
            if present($key, overlay.$field.is_some()) {
                base.$field.clone_from(&overlay.$field);
            }
        };
    }
    if present("vm", overlay.vm.is_some()) {
        match &overlay.vm {
            None => base.vm = None,
            Some(vm) => {
                let base = base.vm.get_or_insert_with(Default::default);
                macro_rules! vm_field {
                    ($key:literal, $field:ident) => {
                        if present(concat!("vm.", $key), vm.$field.is_some()) {
                            base.$field.clone_from(&vm.$field);
                        }
                    };
                }
                vm_field!("backend", backend);
                vm_field!("assetsDir", assets_dir);
                vm_field!("workspaceMode", workspace_mode);
                vm_field!("defaultExecution", default_execution);
                vm_field!("defaultMemMb", default_mem_mb);
                vm_field!("defaultCpus", default_cpus);
                vm_field!("defaultDiskMb", default_disk_mb);
            }
        }
    }
    replace_present!("model", model);
    replace_present!("maxTurns", max_turns);
    replace_present!("maxTokens", max_tokens);
    replace_present!("autoCompact", auto_compact);
    replace_present!("compactThreshold", compact_threshold);
    replace_present!("autoSelectMcp", auto_select_mcp);
    replace_present!("autoSelectMcpTopK", auto_select_mcp_top_k);
    replace_present!("toolAutoSelectTopK", tool_auto_select_top_k);
    replace_present!("coreTools", core_tools);
    replace_present!("mcpNoMatchPolicy", mcp_no_match_policy);
    replace_present!("mcpSafeTools", mcp_safe_tools);
    replace_present!("tokenMode", token_mode);
    if present("contextBudget", overlay.context_budget.is_some()) {
        if let Some(overlay_budget) = &overlay.context_budget {
            base.context_budget
                .get_or_insert_with(ContextBudgetSettings::default)
                .merge_from(overlay_budget);
        } else {
            base.context_budget = None;
        }
    }
    replace_present!("promptProfile", prompt_profile);
    replace_present!("skillDisclosure", skill_disclosure);
    replace_present!("proxy", proxy);
    replace_present!("proxyMode", proxy_mode);
    replace_present!("localHistoryRedaction", local_history_redaction);
    replace_present!("dreamEnabled", dream_enabled);
    replace_present!("dreamIdleMinutes", dream_idle_minutes);
    replace_present!("skillIndexMaxTokens", skill_index_max_tokens);
    replace_present!("compactMaxTokens", compact_max_tokens);
    replace_present!("contextWindow", context_window);
    replace_present!("thinking", thinking);
    if let Some(hooks) = &overlay.hooks {
        base.hooks = Some(deep_merge_values(base.hooks.as_ref(), hooks));
    }
    if let Some(permissions) = &overlay.permissions {
        let merged = base.permissions.get_or_insert_with(Default::default);
        if let Some(allow) = &permissions.allow {
            merged.allow = Some(merge_unique_strings(merged.allow.take(), allow));
        }
        if let Some(deny) = &permissions.deny {
            merged.deny = Some(merge_unique_strings(merged.deny.take(), deny));
        }
        if permissions.default_mode.is_some() {
            merged.default_mode.clone_from(&permissions.default_mode);
        }
    }
    if let Some(environment) = &overlay.env {
        let merged = base.env.get_or_insert_with(Default::default);
        merged.extend(environment.clone());
    }
    if let Some(servers) = &overlay.mcp_servers {
        let merged = base.mcp_servers.get_or_insert_with(Default::default);
        merged.extend(servers.clone());
    }
    replace_present!("models", models);
    replace_present!("compactModel", compact_model);
    if present("jev", overlay.jev.is_some()) {
        // Deep-merge like executables: a partial overlay (e.g. only
        // "enabled": false) must not wipe a key set at the base layer.
        let overlay_jev = overlay.jev.clone().expect("checked is_some");
        base.jev = Some(match &base.jev {
            Some(existing) => {
                let existing = serde_json::to_value(existing).unwrap_or_default();
                let merged =
                    remove_null_values(serde_json::to_value(&overlay_jev).unwrap_or_default());
                serde_json::from_value(deep_merge_values(Some(&existing), &merged))
                    .unwrap_or(overlay_jev)
            }
            None => overlay_jev,
        });
    }
    if present(
        "charsPerToken",
        overlay.chars_per_token != default_chars_per_token(),
    ) {
        base.chars_per_token = overlay.chars_per_token;
    }
    replace_present!("docModel", doc_model);
    replace_present!("videoModels", video_models);
    replace_present!("attachmentConverter", attachment_converter);
    if let Some(executables) = &overlay.executables {
        base.executables = Some(match &base.executables {
            Some(existing) => {
                let existing = serde_json::to_value(existing).unwrap_or_default();
                let overlay =
                    remove_null_values(serde_json::to_value(executables).unwrap_or_default());
                serde_json::from_value(deep_merge_values(Some(&existing), &overlay))
                    .unwrap_or_else(|_| executables.clone())
            }
            None => executables.clone(),
        });
    }
    replace_present!("providerBilling", provider_billing);
    base.extra.extend(overlay.extra.clone());
}

fn merge_unique_strings(existing: Option<Vec<String>>, added: &[String]) -> Vec<String> {
    let mut merged = existing.unwrap_or_default();
    merged.extend_from_slice(added);
    merged.sort();
    merged.dedup();
    merged
}

fn remove_null_values(value: Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key, remove_null_values(value)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.into_iter().map(remove_null_values).collect()),
        other => other,
    }
}

fn deep_merge_values(base: Option<&Value>, overlay: &Value) -> Value {
    let Some(base) = base else {
        return overlay.clone();
    };
    match (base, overlay) {
        (Value::Object(base), Value::Object(overlay)) => {
            let mut merged = base.clone();
            for (key, value) in overlay {
                let next = deep_merge_values(merged.get(key), value);
                merged.insert(key.clone(), next);
            }
            Value::Object(merged)
        }
        (Value::Array(base), Value::Array(overlay)) => {
            let mut merged = base.clone();
            for value in overlay {
                if !merged.contains(value) {
                    merged.push(value.clone());
                }
            }
            Value::Array(merged)
        }
        _ => overlay.clone(),
    }
}

/// Pure configuration merge. No files, process environment, or global state
/// are read or modified here.
pub fn resolve_layers(
    layers: &[ConfigLayer],
    environment: &ConfigEnvironment,
    cwd: &Path,
) -> ResolvedConfig {
    let mut settings = SettingsFile::default();
    let mut field_sources = built_in_sources();
    let mut diagnostics = Vec::new();

    for layer in layers {
        let mut filtered;
        let layer = if matches!(
            layer.source,
            ConfigSource::Project { .. } | ConfigSource::Local { .. }
        ) && (layer.has("vm") || layer.has("env.NONOCLAW_VM_DIR"))
        {
            filtered = layer.clone();
            filtered.present_fields.remove("vm");
            filtered.settings.vm = None;
            filtered.present_fields.remove("env.NONOCLAW_VM_DIR");
            if let Some(env) = &mut filtered.settings.env {
                env.remove("NONOCLAW_VM_DIR");
            }
            diagnostics.push(ConfigDiagnostic::warning(
                "project_vm_ignored",
                "项目文件不能覆盖执行位置、虚拟机配置或镜像目录。",
                Some(
                    if layer.has("vm") {
                        "vm"
                    } else {
                        "env.NONOCLAW_VM_DIR"
                    }
                    .into(),
                ),
                layer.source.clone(),
                "请在全局设置或可信的 --settings 文件中配置 vm。",
            ));
            &filtered
        } else {
            layer
        };
        diagnose_overrides(&settings, layer, &field_sources, &mut diagnostics);
        merge_settings_value(&mut settings, &layer.settings, Some(&layer.present_fields));
        record_layer_sources(layer, &mut field_sources);
    }

    // File-defined env is a fallback; actual process environment wins.
    let mut effective_environment = settings.env.clone().unwrap_or_default();
    for (key, value) in &environment.values {
        effective_environment.insert(key.clone(), value.clone());
        if settings
            .env
            .as_ref()
            .is_some_and(|configured| configured.contains_key(key))
        {
            set_scalar_source(
                &mut field_sources,
                &format!("env.{key}"),
                ConfigSource::Environment {
                    variable: key.clone(),
                },
            );
        }
    }
    let environment = ConfigEnvironment {
        values: effective_environment,
    };

    validate_settings(&settings, &environment, &field_sources, &mut diagnostics);
    record_environment_reference_sources(&settings, &environment, &mut field_sources);

    let (active_model, active_source) = resolve_active_model(&settings, &field_sources);
    let mut mcp_servers: Vec<ResolvedMcpServer> = settings
        .mcp_servers
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|(name, mut config)| {
            config.command = resolve_from_environment(&config.command, &environment);
            config.args = config
                .args
                .into_iter()
                .map(|arg| resolve_from_environment(&arg, &environment))
                .collect();
            config.env = config
                .env
                .into_iter()
                .map(|(key, value)| (key, resolve_from_environment(&value, &environment)))
                .collect();
            let source = field_sources
                .get(&format!("mcpServers.{name}"))
                .and_then(|sources| sources.last())
                .cloned()
                .unwrap_or(ConfigSource::BuiltIn);
            ResolvedMcpServer {
                name,
                config,
                source,
            }
        })
        .collect();
    mcp_servers.sort_by(|a, b| a.name.cmp(&b.name));

    ResolvedConfig {
        settings,
        environment,
        cwd: cwd.to_path_buf(),
        settings_path: None,
        explicit_mcp_path: None,
        active_model: Resolved {
            value: active_model,
            source: active_source,
        },
        mcp_servers,
        diagnostics,
        field_sources,
        agent_profiles: HashMap::new(),
        client_factory: Arc::new(ClientFactory::new()),
    }
}

/// Canonical loader used by CLI, Web, remote server, subagents, compaction,
/// and document-model callers.
pub fn load_resolved_config(
    cwd: &Path,
    explicit_settings: Option<&Path>,
    explicit_mcp: Option<&Path>,
) -> ResolvedConfig {
    let mut diagnostics = Vec::new();
    let mut layers = Vec::new();

    if let Some(home) = nonoclaw_config_dir() {
        let path = home.join("settings.json");
        load_settings_layer(
            &path,
            ConfigSource::User { path: path.clone() },
            false,
            &mut layers,
            &mut diagnostics,
        );
    }
    let project = cwd.join(".nonoclaw/settings.json");
    load_settings_layer(
        &project,
        ConfigSource::Project {
            path: project.clone(),
        },
        false,
        &mut layers,
        &mut diagnostics,
    );
    let local = cwd.join(".nonoclaw/settings.local.json");
    load_settings_layer(
        &local,
        ConfigSource::Local {
            path: local.clone(),
        },
        false,
        &mut layers,
        &mut diagnostics,
    );
    if let Some(path) = explicit_settings {
        load_settings_layer(
            path,
            ConfigSource::ExplicitSettings {
                path: path.to_path_buf(),
            },
            true,
            &mut layers,
            &mut diagnostics,
        );
    }
    let standalone_mcp = cwd.join(".nonoclaw/mcp.json");
    load_mcp_layer(
        &standalone_mcp,
        ConfigSource::StandaloneMcp {
            path: standalone_mcp.clone(),
        },
        false,
        &mut layers,
        &mut diagnostics,
    );
    if let Some(path) = explicit_mcp {
        load_mcp_layer(
            path,
            ConfigSource::ExplicitMcp {
                path: path.to_path_buf(),
            },
            true,
            &mut layers,
            &mut diagnostics,
        );
    }

    let mut resolved = resolve_layers(&layers, &ConfigEnvironment::capture(), cwd);
    diagnostics.append(&mut resolved.diagnostics);
    resolved.diagnostics = diagnostics;
    resolved.settings_path = explicit_settings.map(Path::to_path_buf);
    resolved.explicit_mcp_path = explicit_mcp.map(Path::to_path_buf);
    load_agent_profiles(&mut resolved);
    resolved
}

fn load_settings_layer(
    path: &Path,
    source: ConfigSource,
    required: bool,
    layers: &mut Vec<ConfigLayer>,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !required => return,
        Err(error) => {
            diagnostics.push(ConfigDiagnostic::error(
                "settings_read_failed",
                format!("cannot read settings file: {error}"),
                None,
                Some(source),
                "Check that the path exists and is readable.",
            ));
            return;
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            diagnostics.push(ConfigDiagnostic::error(
                "settings_json_invalid",
                format!(
                    "invalid JSON at line {}, column {}: {error}",
                    error.line(),
                    error.column()
                ),
                None,
                Some(source),
                "Fix the JSON syntax; this layer was ignored.",
            ));
            return;
        }
    };
    diagnose_unknown_fields(&value, &source, diagnostics);
    match ConfigLayer::from_json(source.clone(), value) {
        Ok(layer) => layers.push(layer),
        Err(error) => diagnostics.push(ConfigDiagnostic::error(
            "settings_value_invalid",
            format!("invalid setting value: {error}"),
            field_from_serde_error(&error),
            Some(source),
            "Use the documented type for this field; this layer was ignored.",
        )),
    }
}

fn load_mcp_layer(
    path: &Path,
    source: ConfigSource,
    required: bool,
    layers: &mut Vec<ConfigLayer>,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !required => return,
        Err(error) => {
            diagnostics.push(ConfigDiagnostic::error(
                "mcp_read_failed",
                format!("cannot read MCP config: {error}"),
                Some("mcpServers".into()),
                Some(source),
                "Check that the path exists and is readable.",
            ));
            return;
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            diagnostics.push(ConfigDiagnostic::error(
                "mcp_json_invalid",
                format!(
                    "invalid JSON at line {}, column {}: {error}",
                    error.line(),
                    error.column()
                ),
                Some("mcpServers".into()),
                Some(source),
                "Fix the MCP JSON syntax; this source was ignored.",
            ));
            return;
        }
    };
    diagnose_mcp_unknown_fields(&value, &source, diagnostics);
    let wrapped = serde_json::json!({
        "mcpServers": value.get("mcpServers").cloned().unwrap_or_else(|| Value::Object(Default::default()))
    });
    match ConfigLayer::from_json(source.clone(), wrapped) {
        Ok(layer) => layers.push(layer),
        Err(error) => diagnostics.push(ConfigDiagnostic::error(
            "mcp_value_invalid",
            format!("invalid MCP server field: {error}"),
            Some("mcpServers".into()),
            Some(source),
            "Each server requires a string command; type defaults to stdio.",
        )),
    }
}

fn load_agent_profiles(resolved: &mut ResolvedConfig) {
    let references: Vec<(String, ConfigSource)> = resolved
        .all_models()
        .iter()
        .filter_map(|model| {
            model.profile.as_ref().map(|profile| {
                let source = resolved
                    .source_for(&format!("models.{}.profile", model.name))
                    .last()
                    .cloned()
                    .unwrap_or_else(|| resolved.active_model.source.clone());
                (profile.clone(), source)
            })
        })
        .collect();
    for (profile_name, source) in references {
        if resolved.agent_profiles.contains_key(&profile_name) {
            continue;
        }
        match crate::agents::load_profile(&resolved.cwd, &profile_name) {
            Some(profile) => {
                resolved.agent_profiles.insert(profile_name, profile);
            }
            None => resolved.diagnostics.push(ConfigDiagnostic::warning(
                "agent_profile_not_found",
                format!("model references unknown agent profile `{profile_name}`"),
                Some("models.*.profile".to_string()),
                Some(source),
                format!("Create .nonoclaw/agents/{profile_name}.md or remove the reference."),
            )),
        }
    }
}

/// Validate an isolated draft without applying environment variables or launching tools.
pub fn draft_diagnostics(settings: &SettingsFile) -> Vec<ConfigDiagnostic> {
    let mut diagnostics = Vec::new();
    let mut environment = ConfigEnvironment::capture();
    if let Some(defaults) = &settings.env {
        for (key, value) in defaults {
            environment
                .values
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
    }
    validate_settings(settings, &environment, &BTreeMap::new(), &mut diagnostics);
    diagnostics
}

fn validate_settings(
    settings: &SettingsFile,
    environment: &ConfigEnvironment,
    field_sources: &BTreeMap<String, Vec<ConfigSource>>,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    let source = |field: &str| {
        field_sources
            .get(field)
            .and_then(|sources| sources.last())
            .cloned()
    };
    if let Some(value) = &settings.thinking {
        if !matches!(value, Value::Bool(false) | Value::Null) && parse_thinking(value).is_none() {
            diagnostics.push(ConfigDiagnostic::error(
                "invalid_thinking",
                "thinking 应为布尔值、自适应配置或带正整数 budget_tokens 的预算配置。",
                Some("thinking".into()),
                source("thinking"),
                "例如 true 或 {\"type\":\"enabled\",\"budget_tokens\":4096}。",
            ));
        }
    }
    if settings.compact_threshold == Some(0) {
        diagnostics.push(ConfigDiagnostic::error(
            "invalid_compact_threshold",
            "compactThreshold must be greater than zero",
            Some("compactThreshold".into()),
            source("compactThreshold"),
            "Use autoCompact=false to disable automatic compaction.",
        ));
    }
    if settings.chars_per_token == 0 {
        diagnostics.push(ConfigDiagnostic::error(
            "invalid_chars_per_token",
            "charsPerToken must be greater than zero",
            Some("charsPerToken".into()),
            source("charsPerToken"),
            "Set charsPerToken to a positive integer (typically 2-4).",
        ));
    }
    if let Some(mode) = settings.token_mode.as_deref() {
        if !matches!(mode.to_ascii_lowercase().as_str(), "standard" | "ultra") {
            diagnostics.push(ConfigDiagnostic::error(
                "invalid_token_mode",
                format!("unknown token mode `{mode}`"),
                Some("tokenMode".into()),
                source("tokenMode"),
                "Use standard or ultra.",
            ));
        }
    }
    if let Some(mode) = settings.proxy_mode.as_deref() {
        if !matches!(
            mode.trim().to_ascii_lowercase().as_str(),
            "" | "auto" | "on" | "off"
        ) {
            diagnostics.push(ConfigDiagnostic::warning(
                "invalid_proxy_mode",
                format!("unknown proxyMode `{mode}`"),
                Some("proxyMode".into()),
                source("proxyMode"),
                "Use auto, on, or off. Unknown values behave as auto.",
            ));
        }
    }
    if let Some(profile) = settings.prompt_profile.as_deref() {
        if !matches!(
            profile.to_ascii_lowercase().as_str(),
            "full" | "minimal" | "ultra" | "lean"
        ) {
            diagnostics.push(ConfigDiagnostic::error(
                "invalid_prompt_profile",
                format!("unknown prompt profile `{profile}`"),
                Some("promptProfile".into()),
                source("promptProfile"),
                "Use full, minimal, ultra, or lean.",
            ));
        }
    }
    if let Some(context_budget) = &settings.context_budget {
        for (field, value) in context_budget.fields() {
            if value == Some(0) {
                let path = format!("contextBudget.{field}");
                diagnostics.push(ConfigDiagnostic::error(
                    "invalid_context_budget",
                    format!("{path} must be greater than zero"),
                    Some(path.clone()),
                    source(&path).or_else(|| source("contextBudget")),
                    "Use a positive token budget.",
                ));
            }
        }
    }
    if let Some(disclosure) = settings.skill_disclosure.as_deref() {
        if !matches!(
            disclosure.to_ascii_lowercase().as_str(),
            "all" | "index" | "search"
        ) {
            diagnostics.push(ConfigDiagnostic::error(
                "invalid_skill_disclosure",
                format!("unknown skill disclosure policy `{disclosure}`"),
                Some("skillDisclosure".into()),
                source("skillDisclosure"),
                "Use all, index, or search.",
            ));
        }
    }
    if settings.skill_index_max_tokens == Some(0) {
        diagnostics.push(ConfigDiagnostic::error(
            "invalid_skill_index_budget",
            "skillIndexMaxTokens must be greater than zero",
            Some("skillIndexMaxTokens".into()),
            source("skillIndexMaxTokens"),
            "Use a positive token budget (typically 250-500).",
        ));
    }
    if settings.tool_auto_select_top_k == Some(0) || settings.auto_select_mcp_top_k == Some(0) {
        diagnostics.push(ConfigDiagnostic::error(
            "invalid_tool_auto_select_top_k",
            "tool selection top-k must be greater than zero",
            Some("toolAutoSelectTopK".into()),
            source("toolAutoSelectTopK"),
            "Use a positive cap (typically 3-5).",
        ));
    }
    if let Some(policy) = settings.mcp_no_match_policy.as_deref() {
        if !matches!(
            policy.to_ascii_lowercase().as_str(),
            "none" | "safe" | "all"
        ) {
            diagnostics.push(ConfigDiagnostic::error(
                "invalid_mcp_no_match_policy",
                format!("unknown MCP no-match policy `{policy}`"),
                Some("mcpNoMatchPolicy".into()),
                source("mcpNoMatchPolicy"),
                "Use none, safe, or all.",
            ));
        }
    }
    if let Some(permissions) = &settings.permissions {
        if let Some(mode) = &permissions.default_mode {
            if PermissionMode::from_kebab(mode).is_none() {
                diagnostics.push(ConfigDiagnostic::error(
                    "invalid_permission_mode",
                    format!("unknown permission mode `{mode}`"),
                    Some("permissions.defaultMode".into()),
                    source("permissions.defaultMode"),
                    "Use default, acceptEdits, auto, bypassPermissions, or plan.",
                ));
            }
        }
        let allow: BTreeSet<_> = permissions
            .allow
            .iter()
            .flatten()
            .map(String::as_str)
            .collect();
        let deny: BTreeSet<_> = permissions
            .deny
            .iter()
            .flatten()
            .map(String::as_str)
            .collect();
        for conflict in allow.intersection(&deny) {
            diagnostics.push(ConfigDiagnostic::warning(
                "permission_conflict",
                format!("tool pattern `{conflict}` appears in both allow and deny"),
                Some("permissions".into()),
                source("permissions.deny"),
                "Remove it from one list; deny takes precedence at runtime.",
            ));
        }
    }

    let models = settings.models.as_deref().unwrap_or_default();
    let mut names = BTreeSet::new();
    let mut defaults = Vec::new();
    for (index, model) in models.iter().enumerate() {
        let base = format!("models[{index}]");
        if !names.insert(model.name.as_str()) {
            diagnostics.push(ConfigDiagnostic::error(
                "duplicate_model",
                format!("duplicate model name `{}`", model.name),
                Some(format!("{base}.name")),
                source("models"),
                "Give every model profile a unique name.",
            ));
        }
        if model.default && model.is_conversation_model() {
            defaults.push(model.name.as_str());
        }
        for role in &model.role {
            if !matches!(role.as_str(), "main" | "doc" | "compact" | "subagent") {
                diagnostics.push(ConfigDiagnostic::warning(
                    "unknown_model_role",
                    format!("model `{}` has unknown role `{role}`", model.name),
                    Some(format!("{base}.role")),
                    source("models"),
                    "Use main, doc, compact, or subagent.",
                ));
            }
        }
        if let Some(format) = model.api_format.as_deref() {
            if parse_model_api_format(format).is_none() {
                diagnostics.push(ConfigDiagnostic::error(
                    "invalid_api_format",
                    format!("model `{}` has unknown apiFormat `{format}`", model.name),
                    Some(format!("{base}.apiFormat")),
                    source("models"),
                    "Use anthropic, openai, or an explicit *-compatible alias.",
                ));
            }
        }
        if model.chars_per_token == Some(0) {
            diagnostics.push(ConfigDiagnostic::error(
                "invalid_model_chars_per_token",
                format!("model `{}` has charsPerToken 0", model.name),
                Some(format!("{base}.charsPerToken")),
                source("models"),
                "Set a positive integer.",
            ));
        }
        diagnose_missing_env_reference(
            &model.api_key,
            &format!("{base}.apiKey"),
            source("models"),
            environment,
            diagnostics,
        );
        diagnose_missing_env_reference(
            &model.base_url,
            &format!("{base}.baseUrl"),
            source("models"),
            environment,
            diagnostics,
        );
    }
    if let Some(selected) = settings.model.as_deref() {
        if !defaults.is_empty() {
            diagnostics.push(ConfigDiagnostic::warning(
                "default_model_shadowed",
                format!(
                    "model 已指定 {selected}，将覆盖 models 中的默认标记（{}）。",
                    defaults.join(", ")
                ),
                Some("model".into()),
                source("model"),
                "请只保留一种默认模型设置。",
            ));
        }
    } else if defaults.is_empty() {
        if let Some(first) = models.iter().find(|m| m.is_conversation_model()) {
            diagnostics.push(ConfigDiagnostic {
                severity: DiagnosticSeverity::Info,
                code: "no_default_model".into(),
                message: format!("未指定默认模型，使用首个对话模型 {}。", first.name),
                field: Some("models".into()),
                source: source("models"),
                related_source: None,
                suggestion: "可以设置 model，或在一个对话模型上设置 default。".into(),
            });
        }
    }
    if defaults.len() > 1 {
        diagnostics.push(ConfigDiagnostic::warning(
            "multiple_default_models",
            format!(
                "multiple models are marked default: {}",
                defaults.join(", ")
            ),
            Some("models.default".into()),
            source("models"),
            "Keep one default flag, or remove the flags when model is set.",
        ));
    }
    if let Some(model) = settings.model.as_deref() {
        if !models.is_empty() && !models.iter().any(|profile| profile.name == model) {
            diagnostics.push(ConfigDiagnostic::warning(
                "active_model_not_found",
                format!("model references unknown profile `{model}`"),
                Some("model".into()),
                source("model"),
                "Add the profile to models[] or choose an existing model name.",
            ));
        }
    }
    if let Some(name) = settings.compact_model.as_deref() {
        if !models.iter().any(|profile| profile.name == name) {
            diagnostics.push(ConfigDiagnostic::warning(
                "compact_model_not_found",
                format!("compactModel references unknown model `{name}`"),
                Some("compactModel".into()),
                source("compactModel"),
                "Add that model profile or remove compactModel to use the conversation model.",
            ));
        }
    }
    match &settings.doc_model {
        Some(DocModelSetting::Name(name))
            if !models.iter().any(|profile| profile.name == *name) =>
        {
            diagnostics.push(ConfigDiagnostic::warning(
                "doc_model_not_found",
                format!("docModel references unknown model `{name}`"),
                Some("docModel".into()),
                source("docModel"),
                "Add that model profile or configure docModel inline.",
            ));
        }
        Some(DocModelSetting::Full(config)) => {
            diagnose_missing_env_reference(
                &config.base_url,
                "docModel.baseUrl",
                source("docModel"),
                environment,
                diagnostics,
            );
            diagnose_missing_env_reference(
                &config.api_key,
                "docModel.apiKey",
                source("docModel"),
                environment,
                diagnostics,
            );
        }
        _ => {}
    }
    if let Some(servers) = &settings.mcp_servers {
        for (name, server) in servers {
            diagnose_missing_env_reference(
                &server.command,
                &format!("mcpServers.{name}.command"),
                source(&format!("mcpServers.{name}")),
                environment,
                diagnostics,
            );
            for (index, argument) in server.args.iter().enumerate() {
                diagnose_missing_env_reference(
                    argument,
                    &format!("mcpServers.{name}.args[{index}]"),
                    source(&format!("mcpServers.{name}")),
                    environment,
                    diagnostics,
                );
            }
            for (key, value) in &server.env {
                diagnose_missing_env_reference(
                    value,
                    &format!("mcpServers.{name}.env.{key}"),
                    source(&format!("mcpServers.{name}")),
                    environment,
                    diagnostics,
                );
            }
        }
    }
    validate_executable_settings(settings, field_sources, diagnostics);
}

fn validate_executable_settings(
    settings: &SettingsFile,
    sources: &BTreeMap<String, Vec<ConfigSource>>,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    let Some(executables) = &settings.executables else {
        return;
    };
    for (entry_name, entry) in executables.entries() {
        let base = format!("executables.{entry_name}");
        let source = |suffix: &str| {
            sources
                .get(&format!("{base}.{suffix}"))
                .or_else(|| sources.get(&base))
                .and_then(|items| items.last())
                .cloned()
        };
        if entry.path.is_none() && entry.version.is_none() {
            diagnostics.push(ConfigDiagnostic::warning(
                "executable_entry_empty",
                format!("{base} defines neither path nor version"),
                Some(base.clone()),
                source("path"),
                "Set path and/or exact version, or remove the empty entry.",
            ));
        }
        if let Some(path) = entry.path.as_deref() {
            let supported_prefix = path == "${HOME}"
                || path.starts_with("${HOME}/")
                || path == "${WORKSPACE}"
                || path.starts_with("${WORKSPACE}/");
            if path.is_empty()
                || (!Path::new(path).is_absolute() && !supported_prefix)
                || (path.starts_with("${") && !supported_prefix)
            {
                diagnostics.push(ConfigDiagnostic::error(
                    "executable_path_invalid",
                    format!(
                        "{base}.path must be absolute or start with ${{HOME}} or ${{WORKSPACE}}"
                    ),
                    Some(format!("{base}.path")),
                    source("path"),
                    "Use one executable path without shell syntax or extra arguments.",
                ));
            }
        }
        if entry.version.as_deref().is_some_and(str::is_empty) {
            diagnostics.push(ConfigDiagnostic::error(
                "executable_version_empty",
                format!("{base}.version cannot be empty"),
                Some(format!("{base}.version")),
                source("version"),
                "Set an exact version or remove the version field.",
            ));
        }
    }
}

/// Extract environment variable names referenced by a settings string.
///
/// Mirrors the runtime expansion rules: a leading `$VAR` is a whole-value
/// reference (`${VAR}` with nothing else, or `$VAR` alone), while `${VAR}`
/// may be embedded anywhere (e.g. `"${HOME}/.nonoclaw/..."`) exactly like
/// `nonoclaw_tools::mcp::expand_placeholders`.
fn environment_reference_names(raw: &str) -> Vec<(String, bool)> {
    let mut names = Vec::new();
    let rest = raw;
    // Whole-value reference: `$VAR` or `${VAR}` spanning the entire string.
    if let Some(after) = rest.strip_prefix('$') {
        let whole = if let Some(inner) = after.strip_prefix('{') {
            inner.strip_suffix('}')
        } else {
            // `$VAR` alone (no trailing content): treat as whole reference.
            (!rest.contains('/')).then_some(after)
        };
        if let Some(variable) = whole {
            if !variable.is_empty() {
                names.push((variable.to_string(), true));
                return names;
            }
        }
    }
    // Embedded `${VAR}` references.
    let mut search_from = 0;
    while let Some(start) = rest[search_from..].find("${") {
        let start = start + search_from;
        if let Some(end_rel) = rest[start + 2..].find('}') {
            let end = start + 2 + end_rel;
            let variable = &rest[start + 2..end];
            if !variable.is_empty() {
                names.push((variable.to_string(), false));
            }
            search_from = end + 1;
        } else {
            break;
        }
    }
    names
}

fn diagnose_missing_env_reference(
    raw: &str,
    field: &str,
    source: Option<ConfigSource>,
    environment: &ConfigEnvironment,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    for (variable, _whole) in environment_reference_names(raw) {
        if environment.get(&variable).is_none() {
            diagnostics.push(ConfigDiagnostic::error(
                "environment_reference_missing",
                format!("{field} references unset environment variable `${variable}`"),
                Some(field.into()),
                source.clone(),
                format!("Set {variable} in the process environment or settings env map."),
            ));
        }
    }
}

fn record_environment_reference_sources(
    settings: &SettingsFile,
    environment: &ConfigEnvironment,
    sources: &mut BTreeMap<String, Vec<ConfigSource>>,
) {
    let record = |raw: &str, field: String, sources: &mut BTreeMap<String, Vec<ConfigSource>>| {
        // Only a whole-value reference makes the field env-sourced; embedded
        // `${VAR}` inside a larger string (e.g. an MCP command path) keeps the
        // field attributed to its settings file.
        if let Some((variable, true)) = environment_reference_names(raw).into_iter().next() {
            if environment.get(&variable).is_some() {
                set_scalar_source(
                    sources,
                    &field,
                    ConfigSource::Environment {
                        variable: variable.into(),
                    },
                );
            }
        }
    };

    for model in settings.models.as_deref().unwrap_or_default() {
        record(
            &model.base_url,
            format!("models.{}.baseUrl", model.name),
            sources,
        );
        record(
            &model.api_key,
            format!("models.{}.apiKey", model.name),
            sources,
        );
    }
    if let Some(DocModelSetting::Full(config)) = &settings.doc_model {
        record(&config.base_url, "docModel.baseUrl".into(), sources);
        record(&config.api_key, "docModel.apiKey".into(), sources);
    }
    if let Some(servers) = &settings.mcp_servers {
        for (name, server) in servers {
            record(
                &server.command,
                format!("mcpServers.{name}.command"),
                sources,
            );
            for argument in &server.args {
                if let Some(variable) = argument.strip_prefix('$') {
                    if environment.get(variable).is_some() {
                        push_source(
                            sources,
                            &format!("mcpServers.{name}.args"),
                            ConfigSource::Environment {
                                variable: variable.into(),
                            },
                        );
                    }
                }
            }
            for (key, value) in &server.env {
                record(value, format!("mcpServers.{name}.env.{key}"), sources);
            }
        }
    }
}

fn resolve_active_model(
    settings: &SettingsFile,
    sources: &BTreeMap<String, Vec<ConfigSource>>,
) -> (String, ConfigSource) {
    if let Some(model) = &settings.model {
        return (
            model.clone(),
            sources
                .get("model")
                .and_then(|sources| sources.last())
                .cloned()
                .unwrap_or(ConfigSource::BuiltIn),
        );
    }
    if let Some(model) = settings
        .conversation_models()
        .into_iter()
        .find(|model| model.default)
        .or_else(|| settings.conversation_models().into_iter().next())
    {
        return (
            model.name,
            sources
                .get("models")
                .and_then(|sources| sources.last())
                .cloned()
                .unwrap_or(ConfigSource::BuiltIn),
        );
    }
    (DEFAULT_MODEL.into(), ConfigSource::BuiltIn)
}

fn resolve_from_environment(raw: &str, environment: &ConfigEnvironment) -> String {
    raw.strip_prefix('$')
        .and_then(|variable| environment.get(variable))
        .unwrap_or(raw)
        .to_string()
}

fn built_in_sources() -> BTreeMap<String, Vec<ConfigSource>> {
    [
        "model",
        "maxTurns",
        "maxTokens",
        "autoCompact",
        "compactThreshold",
        "charsPerToken",
        "permissions.defaultMode",
    ]
    .into_iter()
    .map(|field| (field.into(), vec![ConfigSource::BuiltIn]))
    .collect()
}

const MODEL_FIELDS: &[&str] = &[
    "name",
    "label",
    "baseUrl",
    "apiKey",
    "default",
    "role",
    "contextWindow",
    "maxTokens",
    "charsPerToken",
    "profile",
    "apiFormat",
    "billingProvider",
    "reasoningEfforts",
];

fn record_layer_sources(layer: &ConfigLayer, sources: &mut BTreeMap<String, Vec<ConfigSource>>) {
    for field in [
        "model",
        "maxTurns",
        "maxTokens",
        "autoCompact",
        "compactThreshold",
        "autoSelectMcp",
        "autoSelectMcpTopK",
        "toolAutoSelectTopK",
        "coreTools",
        "mcpNoMatchPolicy",
        "mcpSafeTools",
        "tokenMode",
        "contextBudget",
        "promptProfile",
        "skillDisclosure",
        "skillIndexMaxTokens",
        "contextWindow",
        "thinking",
        "compactModel",
        "compactMaxTokens",
        "charsPerToken",
        "docModel",
        "attachmentConverter",
    ] {
        if layer.has(field) {
            set_scalar_source(sources, field, layer.source.clone());
        }
    }
    if layer.has("models") {
        sources.retain(|field, _| !field.starts_with("models"));
        set_scalar_source(sources, "models", layer.source.clone());
        if let Some(models) = &layer.settings.models {
            for (index, model) in models.iter().enumerate() {
                set_scalar_source(
                    sources,
                    &format!("models.{}", model.name),
                    layer.source.clone(),
                );
                for field in MODEL_FIELDS {
                    if layer.has(&format!("models[{index}].{field}")) {
                        set_scalar_source(
                            sources,
                            &format!("models.{}.{field}", model.name),
                            layer.source.clone(),
                        );
                    }
                }
            }
        }
    }
    if let Some(permissions) = &layer.settings.permissions {
        if permissions.allow.is_some() {
            push_source(sources, "permissions.allow", layer.source.clone());
        }
        if permissions.deny.is_some() {
            push_source(sources, "permissions.deny", layer.source.clone());
        }
        if permissions.default_mode.is_some() {
            set_scalar_source(sources, "permissions.defaultMode", layer.source.clone());
        }
    }
    if let Some(hooks) = &layer.settings.hooks {
        for field in collect_present_fields(hooks) {
            let path = if field.is_empty() {
                "hooks".into()
            } else {
                format!("hooks.{field}")
            };
            push_source(sources, &path, layer.source.clone());
        }
        push_source(sources, "hooks", layer.source.clone());
    }
    if let Some(environment) = &layer.settings.env {
        for key in environment.keys() {
            set_scalar_source(sources, &format!("env.{key}"), layer.source.clone());
        }
    }
    if let Some(servers) = &layer.settings.mcp_servers {
        for name in servers.keys() {
            sources.retain(|field, _| !field.starts_with(&format!("mcpServers.{name}.")));
            set_scalar_source(sources, &format!("mcpServers.{name}"), layer.source.clone());
            for field in ["type", "command", "args", "env"] {
                if layer.has(&format!("mcpServers.{name}.{field}")) {
                    set_scalar_source(
                        sources,
                        &format!("mcpServers.{name}.{field}"),
                        layer.source.clone(),
                    );
                }
            }
        }
    }
    for field in &layer.present_fields {
        if field.starts_with("contextBudget.") || field.starts_with("executables.") {
            set_scalar_source(sources, field, layer.source.clone());
        }
    }
    for field in layer.settings.extra.keys() {
        set_scalar_source(sources, field, layer.source.clone());
    }
}

fn set_scalar_source(
    sources: &mut BTreeMap<String, Vec<ConfigSource>>,
    field: &str,
    source: ConfigSource,
) {
    sources.insert(field.into(), vec![source]);
}

fn copy_source(sources: &mut BTreeMap<String, Vec<ConfigSource>>, from: &str, to: &str) {
    if let Some(source) = sources.get(from).and_then(|items| items.last()).cloned() {
        set_scalar_source(sources, to, source);
    }
}

fn push_source(
    sources: &mut BTreeMap<String, Vec<ConfigSource>>,
    field: &str,
    source: ConfigSource,
) {
    let entry = sources.entry(field.into()).or_default();
    if !entry.contains(&source) {
        entry.push(source);
    }
}

fn diagnose_overrides(
    current: &SettingsFile,
    layer: &ConfigLayer,
    sources: &BTreeMap<String, Vec<ConfigSource>>,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    let mut report_override = |field: &str| {
        diagnostics.push(ConfigDiagnostic {
            severity: DiagnosticSeverity::Info,
            code: "value_overridden".into(),
            message: format!("higher-precedence source overrides `{field}`"),
            field: Some(field.into()),
            source: Some(layer.source.clone()),
            related_source: sources.get(field).and_then(|items| items.last()).cloned(),
            suggestion: "Remove one value if the override is unintended.".into(),
        });
    };
    macro_rules! check_override {
        ($key:literal, $field:ident) => {
            if layer.has($key)
                && current.$field.is_some()
                && current.$field != layer.settings.$field
            {
                report_override($key);
            }
        };
    }
    check_override!("model", model);
    check_override!("maxTurns", max_turns);
    check_override!("maxTokens", max_tokens);
    check_override!("autoCompact", auto_compact);
    check_override!("compactThreshold", compact_threshold);
    check_override!("contextWindow", context_window);
    if let (Some(current_servers), Some(new_servers)) =
        (&current.mcp_servers, &layer.settings.mcp_servers)
    {
        for name in new_servers
            .keys()
            .filter(|name| current_servers.contains_key(*name))
        {
            diagnostics.push(ConfigDiagnostic {
                severity: DiagnosticSeverity::Info,
                code: "mcp_server_overridden".into(),
                message: format!("MCP server `{name}` is replaced by a higher-precedence source"),
                field: Some(format!("mcpServers.{name}")),
                source: Some(layer.source.clone()),
                related_source: sources
                    .get(&format!("mcpServers.{name}"))
                    .and_then(|items| items.last())
                    .cloned(),
                suggestion: "Remove the lower-precedence entry if replacement is intended.".into(),
            });
        }
    }
}

fn collect_present_fields(value: &Value) -> BTreeSet<String> {
    fn visit(value: &Value, prefix: &str, fields: &mut BTreeSet<String>) {
        match value {
            Value::Object(object) => {
                for (key, child) in object {
                    let path = if prefix.is_empty() {
                        key.clone()
                    } else {
                        format!("{prefix}.{key}")
                    };
                    fields.insert(path.clone());
                    visit(child, &path, fields);
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    let path = format!("{prefix}[{index}]");
                    fields.insert(path.clone());
                    visit(child, &path, fields);
                }
            }
            _ => {}
        }
    }
    let mut fields = BTreeSet::new();
    visit(value, "", &mut fields);
    fields
}

fn diagnose_unknown_fields(
    value: &Value,
    source: &ConfigSource,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    let Some(object) = value.as_object() else {
        diagnostics.push(ConfigDiagnostic::error(
            "settings_root_invalid",
            "settings root must be a JSON object",
            None,
            Some(source.clone()),
            "Wrap settings fields in a JSON object.",
        ));
        return;
    };
    for key in object.keys().filter(|key| {
        !CONFIG_REFERENCE
            .iter()
            .any(|field| field.name == key.as_str())
    }) {
        unknown_field(key, source, diagnostics);
    }
    if let Some(context_budget) = object.get("contextBudget").and_then(Value::as_object) {
        let known = ContextBudgetSettings::default()
            .fields()
            .map(|(name, _)| name);
        for key in context_budget
            .keys()
            .filter(|key| !known.contains(&key.as_str()))
        {
            unknown_field(&format!("contextBudget.{key}"), source, diagnostics);
        }
    }
    if let Some(permissions) = object.get("permissions").and_then(Value::as_object) {
        for key in permissions
            .keys()
            .filter(|key| !matches!(key.as_str(), "allow" | "deny" | "defaultMode"))
        {
            unknown_field(&format!("permissions.{key}"), source, diagnostics);
        }
    }
    if let Some(models) = object.get("models").and_then(Value::as_array) {
        for (index, model) in models.iter().filter_map(Value::as_object).enumerate() {
            for key in model
                .keys()
                .filter(|key| !MODEL_FIELDS.contains(&key.as_str()))
            {
                unknown_field(&format!("models[{index}].{key}"), source, diagnostics);
            }
        }
    }
    if let Some(doc_model) = object.get("docModel").and_then(Value::as_object) {
        for key in doc_model.keys().filter(|key| {
            !matches!(
                key.as_str(),
                "provider" | "model" | "baseUrl" | "apiKey" | "apiSecret"
            )
        }) {
            unknown_field(&format!("docModel.{key}"), source, diagnostics);
        }
    }
    diagnose_executable_unknown_fields(value, source, diagnostics);
    diagnose_mcp_unknown_fields(value, source, diagnostics);
}

fn diagnose_executable_unknown_fields(
    value: &Value,
    source: &ConfigSource,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    let Some(groups) = value.get("executables").and_then(Value::as_object) else {
        return;
    };
    for (group, group_value) in groups {
        let allowed: &[&str] = match group.as_str() {
            "rust" => &["rustc", "cargo", "rustup"],
            "node" => &["node", "npm", "npx", "corepack"],
            "python" => &["python", "pip", "requireVirtualEnv"],
            _ => {
                unknown_field(&format!("executables.{group}"), source, diagnostics);
                continue;
            }
        };
        let Some(entries) = group_value.as_object() else {
            continue;
        };
        for (entry, entry_value) in entries {
            if !allowed.contains(&entry.as_str()) {
                unknown_field(&format!("executables.{group}.{entry}"), source, diagnostics);
                continue;
            }
            if group == "python" && entry == "requireVirtualEnv" {
                continue;
            }
            if let Some(fields) = entry_value.as_object() {
                for field in fields
                    .keys()
                    .filter(|field| !matches!(field.as_str(), "path" | "version"))
                {
                    unknown_field(
                        &format!("executables.{group}.{entry}.{field}"),
                        source,
                        diagnostics,
                    );
                }
            }
        }
    }
}

fn diagnose_mcp_unknown_fields(
    value: &Value,
    source: &ConfigSource,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    if let Some(root) = value.as_object() {
        if matches!(
            source,
            ConfigSource::StandaloneMcp { .. } | ConfigSource::ExplicitMcp { .. }
        ) {
            for key in root.keys().filter(|key| key.as_str() != "mcpServers") {
                unknown_field(key, source, diagnostics);
            }
        }
    }
    if let Some(servers) = value.get("mcpServers").and_then(Value::as_object) {
        for (name, server) in servers {
            if let Some(server) = server.as_object() {
                for key in server.keys().filter(|key| {
                    !matches!(
                        key.as_str(),
                        "type" | "command" | "args" | "env" | "url" | "headers"
                    )
                }) {
                    unknown_field(&format!("mcpServers.{name}.{key}"), source, diagnostics);
                }
            }
        }
    }
}

fn unknown_field(field: &str, source: &ConfigSource, diagnostics: &mut Vec<ConfigDiagnostic>) {
    diagnostics.push(ConfigDiagnostic::warning(
        "unknown_field",
        format!("unknown configuration field `{field}`"),
        Some(field.into()),
        Some(source.clone()),
        "Check the field spelling or remove it; unknown fields are ignored.",
    ));
}

fn field_from_serde_error(error: &serde_json::Error) -> Option<String> {
    let message = error.to_string();
    message
        .split(" at line")
        .next()
        .and_then(|prefix| prefix.split('`').nth(1))
        .map(ToOwned::to_owned)
}

/// Compatibility loader. New callers should retain the complete
/// [`ResolvedConfig`] instead of dropping provenance and diagnostics.
pub fn load_settings(cwd: &Path, flag_path: Option<&Path>) -> SettingsFile {
    load_resolved_config(cwd, flag_path, None).settings
}

/// Compatibility loader for standalone project MCP configuration. Parsing is
/// delegated to the canonical MCP layer loader so schema behavior cannot drift.
pub fn load_mcp_json(cwd: &Path) -> Option<HashMap<String, McpServerConfig>> {
    let path = cwd.join(".nonoclaw/mcp.json");
    let mut layers = Vec::new();
    let mut diagnostics = Vec::new();
    load_mcp_layer(
        &path,
        ConfigSource::StandaloneMcp { path: path.clone() },
        false,
        &mut layers,
        &mut diagnostics,
    );
    layers.pop()?.settings.mcp_servers
}

/// Readonly outcome of [`apply_proxy_env`]. Safe to show in logs and Insight:
/// `endpoint` is host:port only and never includes proxy userinfo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProxyStatus {
    /// Effective mode: `auto`, `on`, or `off`. Unknown config values become `auto`.
    pub mode: String,
    /// True when `HTTP_PROXY`, `HTTPS_PROXY`, or `ALL_PROXY` is non-empty after the decision.
    pub active: bool,
    /// `none`, `skipped`, `ok`, `failed`, or `invalid`.
    pub probe: String,
    /// Proxy host:port when the URL parsed. No userinfo.
    pub endpoint: Option<String>,
    /// One-line explanation. No proxy credentials.
    pub message: String,
}

impl ProxyStatus {
    pub fn pending() -> Self {
        Self {
            mode: "auto".into(),
            active: false,
            probe: "none".into(),
            endpoint: None,
            message: "proxy settings have not been applied yet".into(),
        }
    }
}

static PROXY_STATUS: Mutex<Option<ProxyStatus>> = Mutex::new(None);

/// Startup decision recorded by the most recent [`apply_proxy_env`] call.
pub fn current_proxy_status() -> ProxyStatus {
    PROXY_STATUS
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .clone()
        .unwrap_or_else(ProxyStatus::pending)
}

fn store_proxy_status(status: &ProxyStatus) {
    *PROXY_STATUS.lock().unwrap_or_else(|err| err.into_inner()) = Some(status.clone());
}

const PROXY_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(800);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProxyMode {
    Auto,
    On,
    Off,
}

impl ProxyMode {
    fn parse(raw: Option<&str>) -> (Self, bool) {
        match raw.map(str::trim).filter(|value| !value.is_empty()) {
            None => (Self::Auto, true),
            Some(value) => match value.to_ascii_lowercase().as_str() {
                "auto" => (Self::Auto, true),
                "on" => (Self::On, true),
                "off" => (Self::Off, true),
                _ => (Self::Auto, false),
            },
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

/// Export `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` (and a default `NO_PROXY`
/// excluding loopback) from `settings.proxy`, subject to `proxyMode`.
///
/// Must run before any reqwest client is built — reqwest snapshots proxy env
/// vars at `Client::builder().build()` time. The shared factory client is
/// lazy so a later `http_client()` call still observes this decision.
/// Process-provided proxy variables take precedence and are never overwritten.
/// An empty or unparseable URL is not exported. `auto` probes the proxy
/// host:port itself (short TCP timeout, no external URL) and skips the export
/// when that connection fails.
pub fn apply_proxy_env(settings: &SettingsFile) -> ProxyStatus {
    let status = resolve_proxy_status(settings);
    store_proxy_status(&status);
    log_proxy_status(&status);
    status
}

fn log_proxy_status(status: &ProxyStatus) {
    let forced = status.mode == "on" && status.endpoint.is_some();
    let trouble = status.probe == "failed" || status.probe == "invalid" || forced;
    if trouble {
        tracing::warn!(
            mode = %status.mode,
            active = status.active,
            probe = %status.probe,
            endpoint = status.endpoint.as_deref().unwrap_or("-"),
            "{}",
            status.message
        );
    } else {
        tracing::info!(
            mode = %status.mode,
            active = status.active,
            probe = %status.probe,
            endpoint = status.endpoint.as_deref().unwrap_or("-"),
            "{}",
            status.message
        );
    }
}

fn resolve_proxy_status(settings: &SettingsFile) -> ProxyStatus {
    let (mode, mode_ok) = ProxyMode::parse(settings.proxy_mode.as_deref());
    let note = unknown_mode_note(settings.proxy_mode.as_deref(), mode_ok);
    let url = configured_proxy_url(settings);
    let preexisting = proxy_env_is_set();
    let finish = |probe: &str, endpoint: Option<String>, detail: String| ProxyStatus {
        mode: mode.as_str().to_string(),
        active: proxy_env_is_set(),
        probe: probe.to_string(),
        endpoint,
        message: format!("{note}{detail}"),
    };

    if mode == ProxyMode::Off {
        let detail = match (url.is_some(), preexisting) {
            (true, true) => "proxyMode off: settings proxy not exported. Process environment proxy takes precedence.",
            (true, false) => "proxyMode off: settings proxy not exported.",
            (false, true) => "proxyMode off: direct from settings. Process environment proxy takes precedence.",
            (false, false) => "proxyMode off: direct.",
        };
        return finish("skipped", None, detail.to_string());
    }

    let Some(url) = url else {
        let detail = if preexisting {
            "no settings proxy; process environment proxy takes precedence."
        } else {
            "no proxy configured; direct."
        };
        return finish("none", None, detail.to_string());
    };

    let Some((host, port)) = proxy_endpoint(url) else {
        let detail = if preexisting {
            "proxy URL is invalid; not exported. Process environment proxy takes precedence."
        } else {
            "proxy URL is invalid; not exported. Using direct connections."
        };
        return finish("invalid", None, detail.to_string());
    };
    let endpoint = format_endpoint(&host, port);

    if mode == ProxyMode::On {
        export_settings_proxy(url);
        let detail = if preexisting {
            format!("proxyMode on: forcing proxy {endpoint} for variables the process has not set. Process environment proxy variables take precedence. Requests fail if the proxy is down.")
        } else {
            format!("proxyMode on: forcing proxy {endpoint}. Requests fail if the proxy is down.")
        };
        return finish("skipped", Some(endpoint), detail);
    }

    if !proxy_env_gap() {
        let detail = if preexisting {
            format!("process environment proxy takes precedence over settings proxy {endpoint}.")
        } else {
            "process proxy variables are set; settings proxy not exported.".to_string()
        };
        return finish("skipped", Some(endpoint), detail);
    }

    if probe_proxy(&host, port) {
        export_settings_proxy(url);
        let detail = if preexisting {
            format!("proxy {endpoint} reachable; exported where process environment did not already set a proxy.")
        } else {
            format!("proxy {endpoint} reachable; enabled.")
        };
        finish("ok", Some(endpoint), detail)
    } else if preexisting {
        finish(
            "failed",
            Some(endpoint.clone()),
            format!(
                "configured but not enabled (probe failed). {endpoint} Process environment proxy takes precedence."
            ),
        )
    } else {
        finish(
            "failed",
            Some(endpoint.clone()),
            format!("configured but not enabled (probe failed). {endpoint}"),
        )
    }
}

fn unknown_mode_note(raw: Option<&str>, valid: bool) -> String {
    if valid {
        return String::new();
    }
    let shown: String = raw
        .unwrap_or("")
        .chars()
        .filter(|ch| !ch.is_control())
        .take(40)
        .collect();
    format!("unknown proxyMode `{shown}`; using auto. ")
}

fn configured_proxy_url(settings: &SettingsFile) -> Option<&str> {
    settings
        .proxy
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn proxy_env_is_set() -> bool {
    ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"]
        .into_iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
}

fn proxy_env_gap() -> bool {
    ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"]
        .into_iter()
        .any(|key| std::env::var_os(key).is_none())
}

fn export_settings_proxy(proxy: &str) {
    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        if std::env::var_os(key).is_none() {
            std::env::set_var(key, proxy);
        }
    }
    if std::env::var_os("NO_PROXY").is_none() && std::env::var_os("no_proxy").is_none() {
        std::env::set_var("NO_PROXY", "localhost,127.0.0.1,::1");
    }
}

fn proxy_endpoint(raw: &str) -> Option<(String, u16)> {
    let url = reqwest::Url::parse(raw).ok()?;
    match url.scheme() {
        "http" | "https" | "socks5" | "socks5h" | "socks4" | "socks4a" | "socks" => {}
        _ => return None,
    }
    let host = url.host_str()?.to_string();
    if host.is_empty() {
        return None;
    }
    let port = url.port_or_known_default()?;
    Some((host, port))
}

fn format_endpoint(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// TCP connect to the proxy endpoint. Does not dial an external site.
/// The whole attempt is capped by [`PROXY_PROBE_TIMEOUT`], including DNS.
fn probe_proxy(host: &str, port: u16) -> bool {
    let host = host.to_string();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("nonoclaw-proxy-probe".into())
        .spawn(move || {
            let target = if host.contains(':') {
                format!("[{host}]:{port}")
            } else {
                format!("{host}:{port}")
            };
            let ok = match std::net::ToSocketAddrs::to_socket_addrs(target.as_str()) {
                Ok(addrs) => addrs.take(8).any(|addr| {
                    std::net::TcpStream::connect_timeout(&addr, PROXY_PROBE_TIMEOUT).is_ok()
                }),
                Err(_) => false,
            };
            let _ = tx.send(ok);
        });
    // Slack past the connect timeout so a late success is still observed.
    let wait = PROXY_PROBE_TIMEOUT + std::time::Duration::from_millis(200);
    match spawned {
        Ok(_) => rx.recv_timeout(wait).unwrap_or(false),
        Err(_) => false,
    }
}

/// Export the `settings.env` block into the process environment as a
/// fallback for values not already present. Configuration resolution
/// itself stays side-effect free (captured in [`ResolvedConfig`]) — this
/// explicit export step makes file-defined secrets visible to consumers
/// that read plain process env (WebSearch's SERPER/BRAVE/DEEPSEEK keys, Bash tool
/// subprocesses, MCP servers launched without an explicit `env` block).
/// Process-provided variables always win over the settings file.
pub fn apply_settings_env(settings: &SettingsFile) {
    let Some(environment) = &settings.env else {
        return;
    };
    for (key, value) in environment {
        if !value.is_empty() && std::env::var_os(key).is_none() {
            std::env::set_var(key, value);
        }
    }
}

/// Legacy compatibility only. Canonical callers use the captured environment
/// in [`ResolvedConfig`] and never mutate process state while resolving config.
#[deprecated(note = "use load_resolved_config; configuration resolution is side-effect free")]
pub fn apply_env(settings: &SettingsFile) {
    if let Some(environment) = &settings.env {
        for (key, value) in environment {
            if std::env::var_os(key).is_none() {
                std::env::set_var(key, value);
            }
        }
    }
}

fn configured_prompt(settings: &SettingsFile, mode: TokenMode) -> crate::prompt::PromptProfile {
    use crate::prompt::PromptProfile;
    settings
        .prompt_profile
        .as_deref()
        .map(PromptProfile::parse)
        .unwrap_or_else(|| {
            if mode.is_ultra() {
                PromptProfile::Ultra
            } else {
                PromptProfile::default()
            }
        })
}

// Keep the prompt, tool selection and skill disclosure defaults together.
fn profile_options(
    settings: &SettingsFile,
    mode: TokenMode,
    profile: crate::prompt::PromptProfile,
) -> (
    crate::prompt::PromptProfile,
    Vec<String>,
    usize,
    crate::skills::SkillDisclosure,
) {
    use crate::{prompt::PromptProfile, skills::SkillDisclosure, tool_selector};
    let lean = profile == PromptProfile::Lean;
    let core = settings.core_tools.clone().unwrap_or_else(|| {
        if lean {
            tool_selector::lean_core_tools()
        } else if mode.is_ultra() {
            tool_selector::ultra_core_tools()
        } else {
            tool_selector::default_core_tools()
        }
    });
    // A legacy MCP limit must not opt Lean into replaying prior prompts.
    let limit = settings.tool_auto_select_top_k.unwrap_or_else(|| {
        if lean {
            0
        } else {
            settings
                .auto_select_mcp_top_k
                .unwrap_or(if mode.is_ultra() {
                    3
                } else {
                    tool_selector::DEFAULT_TOP_K
                })
        }
    });
    let disclosure = settings
        .skill_disclosure
        .as_deref()
        .map(SkillDisclosure::parse)
        .unwrap_or_else(|| {
            if lean || mode.is_ultra() {
                SkillDisclosure::Search
            } else {
                SkillDisclosure::default()
            }
        });
    (profile, core, limit, disclosure)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(name: &str) -> ConfigSource {
        ConfigSource::ExplicitSettings {
            path: PathBuf::from(name),
        }
    }

    fn layer(name: &str, json: Value) -> ConfigLayer {
        ConfigLayer::from_json(source(name), json).unwrap()
    }

    #[test]
    fn config_reference_and_unknown_field_diagnostics_share_one_field_list() {
        // **Validates: Requirements 2.7, 12.2**
        let names = config_reference()
            .iter()
            .map(|field| field.name)
            .collect::<BTreeSet<_>>();
        assert_eq!(names.len(), config_reference().len());
        assert!(names.contains("models"));
        assert!(names.contains("mcpServers"));
        assert!(names.contains("docModel"));
        assert!(names.contains("tokenMode"));
        assert!(names.contains("contextBudget"));

        let mut diagnostics = Vec::new();
        diagnose_unknown_fields(
            &serde_json::json!({"models": [], "unknownReferenceField": true}),
            &source("reference"),
            &mut diagnostics,
        );
        assert!(diagnostics
            .iter()
            .any(|diagnostic| diagnostic.field.as_deref() == Some("unknownReferenceField")));
        assert!(!diagnostics
            .iter()
            .any(|diagnostic| diagnostic.field.as_deref() == Some("models")));
    }

    #[test]
    fn environment_reference_parsing_handles_embedded_placeholders() {
        // Regression: `diagnose_missing_env_reference` treated the whole
        // string after `$` as a variable name, so MCP commands like
        // `${HOME}/.nvm/.../node` warned about a bogus variable
        // `${HOME}/.nvm/.../node` even though HOME is set.
        let environment = ConfigEnvironment::capture();
        let mut diagnostics = Vec::new();
        diagnose_missing_env_reference(
            "${HOME}/.nvm/versions/node/v24.21.0/bin/node",
            "mcpServers.example.command",
            None,
            &environment,
            &mut diagnostics,
        );
        assert!(
            diagnostics.is_empty(),
            "embedded ${{HOME}} must resolve via the process env: {diagnostics:?}"
        );

        diagnose_missing_env_reference(
            "${NO_SUCH_VAR_FOR_TEST}/bin/tool",
            "mcpServers.x.command",
            None,
            &environment,
            &mut diagnostics,
        );
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].field.as_deref(),
            Some("mcpServers.x.command")
        );

        // Whole-value references keep their original semantics.
        let mut diagnostics = Vec::new();
        diagnose_missing_env_reference(
            "$UNSET_WHOLE_VALUE",
            "models.gpt.apiKey",
            None,
            &environment,
            &mut diagnostics,
        );
        assert_eq!(diagnostics.len(), 1);
    }

    #[test]
    fn env_capture_survives_non_utf8_name_and_decodes_non_utf8_value() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        // Non-UTF-8 *name* is dropped rather than panicking (regression: the
        // old `std::env::vars()` collect would panic the whole capture).
        let bad_name = OsString::from_vec(vec![b'P', 0xff, b'A', b'T', b'H']);
        assert_eq!(decode_env_pair(bad_name, OsString::from("x")), None);

        // Non-UTF-8 *value* is lossily decoded so a `$VAR` reference can still
        // resolve instead of silently remaining the literal `$VAR`.
        let bad_value = OsString::from_vec(vec![0xc3, 0x28]); // invalid UTF-8
        let (key, value) = decode_env_pair(OsString::from("API_KEY"), bad_value).unwrap();
        assert_eq!(key, "API_KEY");
        assert_eq!(value, "\u{fffd}("); // U+FFFD replacement for the bad byte
    }

    #[test]
    fn proxy_and_dream_fields_are_known_config_fields() {
        // Regression: `proxy` (SettingsFile field) and the dream scheduler
        // toggles were missing from CONFIG_REFERENCE, so every real user
        // settings.json tripped a spurious unknown_field warning at startup.
        let names = config_reference()
            .iter()
            .map(|field| field.name)
            .collect::<BTreeSet<_>>();
        assert!(names.contains("proxy"));
        assert!(names.contains("proxyMode"));
        assert!(names.contains("dreamEnabled"));
        assert!(names.contains("dreamIdleMinutes"));
        assert!(names.contains("jev"));
        assert!(names.contains("localHistoryRedaction"));

        let mut diagnostics = Vec::new();
        diagnose_unknown_fields(
            &serde_json::json!({
                "proxy": "http://127.0.0.1:20171",
                "proxyMode": "auto",
                "dreamEnabled": true,
                "dreamIdleMinutes": 15,
                "localHistoryRedaction": false,
                "jev": {"apiKey": "$JEV_API_KEY", "enabled": true}
            }),
            &source("proxy"),
            &mut diagnostics,
        );
        assert!(
            diagnostics.is_empty(),
            "known fields must not warn: {diagnostics:?}"
        );
    }

    #[test]
    fn config_reference_and_typed_fields_are_in_bijection() {
        // The settings schema lives in three places that must stay in sync:
        // the `SettingsFile` struct, the `CONFIG_REFERENCE` list, and the
        // `merge_settings_value` branches. This test closes the gap between
        // the first two by reflecting the struct's serialized keys, so a new
        // field that lands in one but not the other fails here instead of
        // surfacing as a spurious unknown_field warning (or silently dropped
        // data) in production.
        let struct_names = serde_json::to_value(SettingsFile::default())
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<BTreeSet<_>>();
        let reference_names = config_reference()
            .iter()
            .map(|field| field.name.to_string())
            .collect::<BTreeSet<_>>();

        let undocumented = struct_names
            .difference(&reference_names)
            .cloned()
            .collect::<Vec<_>>();
        assert!(
            undocumented.is_empty(),
            "typed SettingsFile fields missing from CONFIG_REFERENCE: {undocumented:?}"
        );

        let unbacked = reference_names
            .iter()
            .filter(|name| !struct_names.contains(*name))
            .cloned()
            .collect::<Vec<_>>();
        assert!(
            unbacked.is_empty(),
            "CONFIG_REFERENCE names with no typed field and no exemption: {unbacked:?}"
        );
    }

    #[test]
    fn video_models_field_is_known_and_parses() {
        // Regression guard: `videoModels` (SettingsFile field) must stay in
        // CONFIG_REFERENCE, otherwise every settings.json using the video
        // module trips a spurious unknown_field warning at startup.
        let names = config_reference()
            .iter()
            .map(|field| field.name)
            .collect::<BTreeSet<_>>();
        assert!(names.contains("videoModels"));

        let mut diagnostics = Vec::new();
        diagnose_unknown_fields(
            &serde_json::json!({
                "videoModels": [
                    {
                        "name": "doubao-seedance-2-0-mini-260615",
                        "baseUrl": "https://ark.cn-beijing.volces.com",
                        "apiKey": "$ARK_PAY_KEY",
                        "default": true
                    }
                ]
            }),
            &source("video"),
            &mut diagnostics,
        );
        assert!(
            diagnostics.is_empty(),
            "videoModels must not warn: {diagnostics:?}"
        );

        let parsed: SettingsFile = serde_json::from_value(serde_json::json!({
            "videoModels": [
                {
                    "name": "doubao-seedance-2-5-260628",
                    "label": "Seedance 2.5",
                    "baseUrl": "https://ark.cn-beijing.volces.com",
                    "apiKey": "$ARK_PAY_KEY",
                    "default": true,
                    "capabilities": {"resolutions": ["480p", "720p", "1080p"]}
                }
            ]
        }))
        .expect("videoModels must parse");
        let profiles = parsed.video_models.expect("videoModels present");
        assert_eq!(profiles.len(), 1);
        assert!(profiles[0].default);
        assert_eq!(profiles[0].label.as_deref(), Some("Seedance 2.5"));
        assert!(format!("{:?}", profiles[0]).contains("[REDACTED]"));
        assert!(!format!("{:?}", profiles[0]).contains("$ARK_PAY_KEY"));
    }

    #[test]
    fn context_budget_unknown_nested_field_is_diagnosed() {
        let mut diagnostics = Vec::new();
        diagnose_unknown_fields(
            &serde_json::json!({
                "contextBudget": {
                    "historyTokens": 12_000,
                    "histroyTokens": 99
                }
            }),
            &source("budget.json"),
            &mut diagnostics,
        );

        assert!(diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "unknown_field"
                && diagnostic.field.as_deref() == Some("contextBudget.histroyTokens")
        }));
        assert!(!diagnostics.iter().any(|diagnostic| {
            diagnostic.field.as_deref() == Some("contextBudget.historyTokens")
        }));
    }

    #[test]
    fn mcp_http_fields_are_known_not_unknown() {
        let mut diagnostics = Vec::new();
        diagnose_mcp_unknown_fields(
            &serde_json::json!({
                "mcpServers": {
                    "remote": {
                        "url": "https://mcp.example.com/mcp",
                        "headers": {"X-Trace": "abc"}
                    },
                    "local": {"command": "npx", "args": ["-y", "pkg"]},
                    "typoed": {"command": "x", "comand": "y"}
                }
            }),
            &source("settings.json"),
            &mut diagnostics,
        );

        assert_eq!(
            diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.code == "unknown_field")
                .map(|diagnostic| diagnostic.field.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("mcpServers.typoed.comand")],
        );
    }

    #[test]
    fn token_policy_validation_rejects_unknown_modes_and_zero_partitions() {
        let resolved = resolve_layers(
            &[layer(
                "invalid-budget.json",
                serde_json::json!({
                    "tokenMode": "extreme",
                    "promptProfile": "tiny",
                    "contextBudget": {
                        "systemPromptTokens": 0,
                        "toolSchemaTokens": 0,
                        "skillIndexTokens": 0,
                        "projectRulesTokens": 0,
                        "memoryTokens": 0,
                        "gitTokens": 0,
                        "singleToolResultTokens": 0,
                        "historyTokens": 0,
                        "attachmentTokens": 0
                    }
                }),
            )],
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );

        for (code, field) in [
            ("invalid_token_mode", "tokenMode"),
            ("invalid_prompt_profile", "promptProfile"),
            ("invalid_context_budget", "contextBudget.systemPromptTokens"),
            ("invalid_context_budget", "contextBudget.toolSchemaTokens"),
            ("invalid_context_budget", "contextBudget.skillIndexTokens"),
            ("invalid_context_budget", "contextBudget.projectRulesTokens"),
            ("invalid_context_budget", "contextBudget.memoryTokens"),
            ("invalid_context_budget", "contextBudget.gitTokens"),
            (
                "invalid_context_budget",
                "contextBudget.singleToolResultTokens",
            ),
            ("invalid_context_budget", "contextBudget.historyTokens"),
            ("invalid_context_budget", "contextBudget.attachmentTokens"),
        ] {
            assert!(
                resolved.diagnostics.iter().any(|diagnostic| {
                    diagnostic.code == code && diagnostic.field.as_deref() == Some(field)
                }),
                "missing {code} diagnostic for {field}"
            );
        }
    }

    #[test]
    fn model_api_format_is_case_insensitive_and_accepts_compatible_aliases() {
        assert_eq!(
            parse_model_api_format("Anthropic"),
            Some(ApiFormat::Anthropic)
        );
        assert_eq!(
            parse_model_api_format("OpenAI-Compatible"),
            Some(ApiFormat::OpenAI)
        );
        assert_eq!(
            parse_model_api_format("openai_compatible"),
            Some(ApiFormat::OpenAI)
        );
        assert_eq!(parse_model_api_format("unknown"), None);

        let resolved = resolve_layers(
            &[layer(
                "models.json",
                serde_json::json!({
                    "model": "sonnet-proxy",
                    "models": [{
                        "name": "sonnet-proxy",
                        "baseUrl": "https://gateway.example/v1",
                        "apiKey": "fixture-key",
                        "apiFormat": "OpenAI-Compatible",
                        "default": true
                    }]
                }),
            )],
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );
        assert_eq!(
            resolved.client_config(Some("sonnet-proxy")).api_format,
            ApiFormat::OpenAI
        );
        assert!(!resolved
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "invalid_api_format"));
    }

    #[test]
    fn reasoning_effort_is_accepted_only_when_declared_for_the_model() {
        // Regression: `reasoningEfforts` must be a *known* model field. The
        // first e2e run showed the validator silently dropping it as unknown,
        // which hid the effort picker entirely.
        let resolved = resolve_layers(
            &[layer(
                "models.json",
                serde_json::json!({
                    "model": "glm-53",
                    "models": [
                        {
                            "name": "glm-53",
                            "label": "GLM 5.3",
                            "baseUrl": "https://open.bigmodel.cn/api/anthropic",
                            "apiKey": "fixture-key",
                            "apiFormat": "anthropic",
                            "default": true,
                            "reasoningEfforts": ["low", "high", "max"]
                        },
                        {
                            "name": "plain",
                            "label": "No dial",
                            "baseUrl": "https://example.invalid",
                            "apiKey": "fixture-key",
                            "apiFormat": "anthropic"
                        }
                    ]
                }),
            )],
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );
        assert!(
            !resolved
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "unknown_field"),
            "reasoningEfforts must be a known model field: {:?}",
            resolved.diagnostics
        );
        let dial = resolved
            .settings
            .models
            .as_ref()
            .and_then(|models| models.iter().find(|model| model.name == "glm-53"))
            .and_then(|model| model.reasoning_efforts.clone());
        assert_eq!(dial, Some(vec!["low".into(), "high".into(), "max".into()]));

        // Declared level -> passed through to the engine options.
        let cfg = resolved.resolve_run(RunConfigOverrides {
            model: Some("glm-53".into()),
            reasoning_effort: Some("max".into()),
            ..Default::default()
        });
        assert_eq!(cfg.options.reasoning_effort.as_deref(), Some("max"));
        assert!(cfg.field_sources.contains_key("reasoningEffort"));

        // Level the model does not declare -> model default, no 400 upstream.
        let cfg = resolved.resolve_run(RunConfigOverrides {
            model: Some("glm-53".into()),
            reasoning_effort: Some("xhigh".into()),
            ..Default::default()
        });
        assert_eq!(cfg.options.reasoning_effort, None);

        // Model without a dial -> never gets an effort.
        let cfg = resolved.resolve_run(RunConfigOverrides {
            model: Some("plain".into()),
            reasoning_effort: Some("high".into()),
            ..Default::default()
        });
        assert_eq!(cfg.options.reasoning_effort, None);

        // Nothing selected -> untouched.
        let cfg = resolved.resolve_run(RunConfigOverrides::default());
        assert_eq!(cfg.options.reasoning_effort, None);
    }

    #[test]
    fn project_env_cannot_redirect_vm_assets() {
        let key = "NONOCLAW_VM_DIR";
        for source in [
            ConfigSource::Project {
                path: "project".into(),
            },
            ConfigSource::Local {
                path: "local".into(),
            },
        ] {
            let trusted = layer(
                "trusted",
                serde_json::json!({"env":{"NONOCLAW_VM_DIR":"trusted"}}),
            );
            let project = ConfigLayer::from_json(
                source,
                serde_json::json!({
                    "env":{"NONOCLAW_VM_DIR":"project","OTHER":"ok"}
                }),
            )
            .unwrap();
            let config = resolve_layers(
                &[trusted, project],
                &ConfigEnvironment::default(),
                Path::new("/p"),
            );
            assert_eq!(config.environment_value(key), Some("trusted"));
            assert_eq!(config.environment_value("OTHER"), Some("ok"));
            assert!(config
                .diagnostics
                .iter()
                .any(|d| d.code == "project_vm_ignored"
                    && d.field.as_deref() == Some("env.NONOCLAW_VM_DIR")));
        }
    }

    #[test]
    fn thinking_accepts_current_and_legacy_forms_and_rejects_invalid_values() {
        use serde_json::json;
        for value in [
            json!(true),
            json!({"type":"adaptive"}),
            json!({"type_field":{"type":"adaptive"}}),
        ] {
            assert!(matches!(
                parse_thinking(&value),
                Some(ThinkingConfig::Adaptive { .. })
            ));
        }
        for value in [
            json!({"budget_tokens":4096}),
            json!({"type":"enabled","budget_tokens":4096}),
        ] {
            assert!(matches!(
                parse_thinking(&value),
                Some(ThinkingConfig::Enabled {
                    budget_tokens: 4096
                })
            ));
        }
        assert!(parse_thinking(&json!(false)).is_none());
        for bad in [
            json!("true"),
            json!({"type":"enabled"}),
            json!({"budget_tokens":0}),
            json!({"type":"other","budget_tokens":42}),
        ] {
            let settings = SettingsFile {
                thinking: Some(bad),
                ..Default::default()
            };
            assert!(draft_diagnostics(&settings)
                .iter()
                .any(|d| d.code == "invalid_thinking"));
        }
    }

    #[test]
    fn defaults_and_vm_trust_follow_the_same_resolved_snapshot() {
        let json = serde_json::json!({"vm":{"defaultExecution":"vm","backend":"firecracker"},
            "models":[{"name":"doc","role":"doc","baseUrl":"x","apiKey":"k"},
                      {"name":"chat","baseUrl":"x","apiKey":"k"}]});
        let mut user = layer("user", json);
        user.source = ConfigSource::User {
            path: "user".into(),
        };
        let mut project = layer(
            "project",
            serde_json::json!({"vm":{"defaultExecution":"host"}}),
        );
        project.source = ConfigSource::Project {
            path: "project".into(),
        };
        let flag = layer("flag", serde_json::json!({"vm":{"defaultCpus":4}}));
        let c = resolve_layers(
            &[user, project, flag],
            &ConfigEnvironment::default(),
            Path::new("/p"),
        );
        let vm = c.settings().vm.as_ref().unwrap();
        assert!(vm.vm_mode());
        assert_eq!(vm.default_cpus, Some(4));
        assert_eq!(vm.backend.as_deref(), Some("firecracker"));
        assert_eq!(c.active_model.value, "chat");
        assert_eq!(c.doc_model().unwrap().model, "doc");
        assert!(c.diagnostics.iter().any(|d| d.code == "project_vm_ignored"));
        assert!(c
            .diagnostics
            .iter()
            .any(|d| d.code == "no_default_model" && d.severity == DiagnosticSeverity::Info));
        let draft = serde_json::from_value(serde_json::json!({"model":"b","models":[
            {"name":"a","baseUrl":"x","apiKey":"k","default":true},{"name":"b","baseUrl":"x","apiKey":"k"}]})).unwrap();
        let diagnostics = draft_diagnostics(&draft);
        assert!(diagnostics
            .iter()
            .any(|d| d.code == "default_model_shadowed"));
        assert!(!diagnostics.iter().any(|d| d.code == "no_default_model"));
    }

    #[test]
    fn chat_presets_apply_to_one_run_without_mutating_project_settings() {
        use crate::prompt::PromptProfile;
        let config = resolve_layers(
            &[layer(
                "chat.json",
                serde_json::json!({"promptProfile":"minimal","tokenMode":"ultra"}),
            )],
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );
        for (preset, mode, profile, limit) in [
            (
                Some(HarnessMode::Lean),
                TokenMode::Standard,
                PromptProfile::Lean,
                0,
            ),
            (
                Some(HarnessMode::Ultra),
                TokenMode::Ultra,
                PromptProfile::Ultra,
                3,
            ),
            (
                Some(HarnessMode::Full),
                TokenMode::Standard,
                PromptProfile::Full,
                crate::tool_selector::DEFAULT_TOP_K,
            ),
            (None, TokenMode::Ultra, PromptProfile::Minimal, 3),
        ] {
            let options = config
                .resolve_run(RunConfigOverrides {
                    harness_mode: preset,
                    ..Default::default()
                })
                .options;
            assert_eq!(options.token_mode, mode);
            assert_eq!(options.prompt_profile, profile);
            assert_eq!(options.tool_auto_select_top_k, limit);
            assert_eq!(
                options.context_budget,
                ContextBudget::resolve(mode, None, None)
            );
        }
    }

    #[test]
    fn lean_profile_preserves_explicit_settings_and_context_budget() {
        let resolve = |json| {
            let config = resolve_layers(
                &[layer("lean.json", json)],
                &ConfigEnvironment::default(),
                Path::new("/project"),
            );
            assert!(!config
                .diagnostics
                .iter()
                .any(|d| d.code == "invalid_prompt_profile"));
            config.resolve_run(RunConfigOverrides::default()).options
        };
        let lean = resolve(serde_json::json!({"autoSelectMcpTopK":15}));
        assert_eq!(lean.prompt_profile, crate::prompt::PromptProfile::Lean);
        let full = resolve(serde_json::json!({"promptProfile":"full"}));
        assert_eq!(full.core_tools, crate::tool_selector::default_core_tools());
        assert_eq!(
            full.tool_auto_select_top_k,
            crate::tool_selector::DEFAULT_TOP_K
        );
        for profile in ["full", "ultra"] {
            let options =
                resolve(serde_json::json!({"promptProfile":profile,"autoSelectMcpTopK":15}));
            assert_eq!(options.tool_auto_select_top_k, 15);
        }
        assert_eq!(
            lean.context_budget,
            resolve(serde_json::json!({})).context_budget
        );
        assert_eq!(
            lean.core_tools,
            ["ToolSearch", "Read", "Edit", "Bash", "Grep", "Glob"]
        );
        assert_eq!(lean.tool_auto_select_top_k, 0);
        assert_eq!(
            lean.skill_disclosure,
            crate::skills::SkillDisclosure::Search
        );
        let custom = resolve(serde_json::json!({
            "promptProfile":"lean", "tokenMode":"ultra", "coreTools":["Read"],
            "autoSelectMcpTopK":15, "toolAutoSelectTopK":2, "skillDisclosure":"all"
        }));
        assert_eq!(custom.core_tools, ["Read"]);
        assert_eq!(custom.tool_auto_select_top_k, 2);
        assert_eq!(custom.skill_disclosure, crate::skills::SkillDisclosure::All);
        assert_eq!(custom.context_budget, ContextBudget::ultra());
    }

    #[test]
    fn ultra_mode_sets_low_payload_defaults_and_explicit_values_win() {
        let ultra_only = resolve_layers(
            &[layer(
                "ultra.json",
                serde_json::json!({"tokenMode": "ultra"}),
            )],
            &ConfigEnvironment::default(),
            Path::new("/project"),
        )
        .resolve_run(RunConfigOverrides::default())
        .options;
        assert_eq!(ultra_only.token_mode, TokenMode::Ultra);
        assert_eq!(
            ultra_only.prompt_profile,
            crate::prompt::PromptProfile::Ultra
        );
        assert_eq!(
            ultra_only.skill_disclosure,
            crate::skills::SkillDisclosure::Search
        );
        assert_eq!(ultra_only.tool_auto_select_top_k, 3);
        assert_eq!(ultra_only.context_budget, ContextBudget::ultra());
        assert_eq!(
            ultra_only.mcp_no_match_policy,
            crate::tool_selector::McpNoMatchPolicy::None
        );

        let layers = vec![
            layer(
                "low.json",
                serde_json::json!({
                    "tokenMode": "ultra",
                    "contextBudget": {
                        "systemPromptTokens": 333,
                        "memoryTokens": 222
                    }
                }),
            ),
            layer(
                "high.json",
                serde_json::json!({
                    "contextBudget": {"memoryTokens": 77},
                    "promptProfile": "full",
                    "skillDisclosure": "index",
                    "toolAutoSelectTopK": 4
                }),
            ),
        ];
        let resolved = resolve_layers(
            &layers,
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );
        let merged_budget = resolved.settings.context_budget.as_ref().unwrap();
        assert_eq!(merged_budget.system_prompt_tokens, Some(333));
        assert_eq!(merged_budget.memory_tokens, Some(77));

        let options = resolved.resolve_run(RunConfigOverrides::default()).options;
        assert_eq!(options.token_mode, TokenMode::Ultra);
        assert_eq!(options.context_budget.system_prompt_tokens, 333);
        assert_eq!(options.context_budget.memory_tokens, 77);
        assert_eq!(
            options.context_budget.tool_schema_tokens,
            ContextBudget::ultra().tool_schema_tokens
        );
        assert_eq!(options.prompt_profile, crate::prompt::PromptProfile::Full);
        assert_eq!(
            options.skill_disclosure,
            crate::skills::SkillDisclosure::Index
        );
        assert_eq!(options.tool_auto_select_top_k, 4);
        assert_eq!(options.core_tools, crate::tool_selector::ultra_core_tools());
        assert_eq!(
            options.mcp_no_match_policy,
            crate::tool_selector::McpNoMatchPolicy::None
        );
    }

    #[test]
    fn scalar_array_permissions_models_hooks_and_mcp_rules_are_explicit() {
        let layers = vec![
            layer(
                "low.json",
                serde_json::json!({
                    "model": "low",
                    "permissions": {"allow": ["Read"], "deny": ["Bash"]},
                    "models": [{"name":"low","baseUrl":"https://low","apiKey":"key"}],
                    "hooks": {"PreToolUse": {"items": ["a"], "timeout": 1}},
                    "mcpServers": {"shared": {"command":"low"}, "kept": {"command":"kept"}}
                }),
            ),
            layer(
                "high.json",
                serde_json::json!({
                    "model": "high",
                    "permissions": {"allow": ["Read", "Edit"], "deny": ["Write"]},
                    "models": [{"name":"high","baseUrl":"https://high","apiKey":"key"}],
                    "hooks": {"PreToolUse": {"items": ["b"], "enabled": true}},
                    "mcpServers": {"shared": {"command":"high"}}
                }),
            ),
        ];
        let resolved = resolve_layers(
            &layers,
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );
        assert_eq!(resolved.active_model.value, "high");
        assert_eq!(resolved.all_models()[0].name, "high");
        let permissions = resolved.settings.permissions.as_ref().unwrap();
        assert_eq!(permissions.allow.as_ref().unwrap(), &vec!["Edit", "Read"]);
        assert_eq!(permissions.deny.as_ref().unwrap(), &vec!["Bash", "Write"]);
        assert_eq!(
            resolved.settings.hooks.as_ref().unwrap()["PreToolUse"]["items"],
            serde_json::json!(["a", "b"])
        );
        assert_eq!(
            resolved
                .mcp_servers
                .iter()
                .find(|s| s.name == "shared")
                .unwrap()
                .config
                .command,
            "high"
        );
        assert!(resolved
            .mcp_servers
            .iter()
            .any(|server| server.name == "kept"));
    }

    #[test]
    fn provenance_tracks_scalar_array_and_nested_explicit_fields() {
        let layers = vec![
            layer(
                "user.json",
                serde_json::json!({
                    "model":"a",
                    "permissions":{"allow":["Read"]},
                    "models":[{
                        "name":"profile",
                        "baseUrl":"https://example",
                        "apiKey":"key",
                        "role":[]
                    }],
                    "mcpServers":{"server":{"command":"tool"}}
                }),
            ),
            layer(
                "project.json",
                serde_json::json!({"model":"b","permissions":{"allow":["Edit"]}}),
            ),
        ];
        let resolved = resolve_layers(
            &layers,
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );
        assert_eq!(resolved.source_for("model"), &[source("project.json")]);
        assert_eq!(
            resolved.source_for("permissions.allow"),
            &[source("user.json"), source("project.json")]
        );
        assert_eq!(
            resolved.source_for("models.profile.role"),
            &[source("user.json")]
        );
        assert!(resolved.source_for("models.profile.default").is_empty());
        assert_eq!(
            resolved.source_for("mcpServers.server.command"),
            &[source("user.json")]
        );
        assert!(resolved.source_for("mcpServers.server.args").is_empty());
    }

    #[test]
    fn draft_validates_model_keys_against_edited_env_without_exporting_them() {
        let mut draft: SettingsFile = serde_json::from_value(serde_json::json!({
            "env": {"NONOCLAW_TEST_DRAFT_MODEL_KEY": "draft-value"},
            "models": [{
                "name": "test",
                "baseUrl": "https://example",
                "apiKey": "$NONOCLAW_TEST_DRAFT_MODEL_KEY"
            }]
        }))
        .unwrap();
        let missing = |settings: &SettingsFile| {
            draft_diagnostics(settings)
                .iter()
                .any(|d| d.code == "environment_reference_missing")
        };
        assert!(!missing(&draft));
        draft.env = None;
        assert!(missing(&draft));
    }

    #[test]
    fn environment_is_an_explicit_input_and_process_value_has_precedence() {
        let layers = vec![layer(
            "settings.json",
            serde_json::json!({
                "env":{"API_KEY":"file-value"},
                "models":[{"name":"m","baseUrl":"https://example","apiKey":"$API_KEY","default":true}]
            }),
        )];
        let environment =
            ConfigEnvironment::from_values([("API_KEY".into(), "process-value".into())]);
        let resolved = resolve_layers(&layers, &environment, Path::new("/project"));
        let client = resolved.client_config(None);
        assert_eq!(client.api_key.as_deref(), Some("process-value"));
        assert_eq!(
            resolved.source_for("env.API_KEY"),
            &[ConfigSource::Environment {
                variable: "API_KEY".into()
            }]
        );
    }

    #[test]
    fn client_factory_selects_profiles_by_purpose_and_caches_switches() {
        let resolved = resolve_layers(
            &[layer(
                "models.json",
                serde_json::json!({
                    "models": [
                        {"name":"main-a","baseUrl":"https://a","apiKey":"key-a","default":true},
                        {"name":"main-b","baseUrl":"https://b","apiKey":"key-b"},
                        {"name":"cheap","baseUrl":"https://cheap","apiKey":"key-c","role":"compact"},
                        {"name":"worker","baseUrl":"https://worker","apiKey":"key-w","role":"subagent"},
                        {"name":"vision","baseUrl":"https://vision","apiKey":"key-v","role":"doc","apiFormat":"openai"}
                    ],
                    "compactModel": "cheap",
                    "docModel": "vision"
                }),
            )],
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );

        assert_eq!(
            resolved.model_for(ClientPurpose::Conversation, Some("main-b")),
            "main-b"
        );
        assert_eq!(
            resolved.model_for(ClientPurpose::Compact, Some("main-b")),
            "cheap"
        );
        assert_eq!(
            resolved.model_for(ClientPurpose::Subagent, Some("main-b")),
            "worker"
        );
        assert_eq!(resolved.model_for(ClientPurpose::Document, None), "vision");

        let first = resolved
            .client_for(ClientPurpose::Conversation, Some("main-a"))
            .unwrap();
        let switched = resolved
            .client_for(ClientPurpose::Conversation, Some("main-b"))
            .unwrap();
        let first_again = resolved
            .client_for(ClientPurpose::Conversation, Some("main-a"))
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &switched));
        assert!(Arc::ptr_eq(&first, &first_again));
        assert_eq!(
            resolved
                .client_for(ClientPurpose::Compact, Some("main-b"))
                .unwrap()
                .base_url(),
            "https://cheap"
        );
        assert_eq!(
            resolved
                .client_for(ClientPurpose::Subagent, Some("main-b"))
                .unwrap()
                .base_url(),
            "https://worker"
        );
        assert_eq!(
            resolved
                .client_for(ClientPurpose::Document, None)
                .unwrap()
                .api_format(),
            ApiFormat::OpenAI
        );
    }

    #[test]
    fn diagnostics_identify_unknown_fields_bad_refs_and_conflicts() {
        let layers = vec![layer(
            "settings.json",
            serde_json::json!({
                "model":"missing",
                "permissions":{"allow":["Bash"],"deny":["Bash"]},
                "models":[
                    {"name":"one","baseUrl":"https://one","apiKey":"$MISSING","default":true},
                    {"name":"two","baseUrl":"https://two","apiKey":"key","default":true}
                ],
                "compactModel":"absent",
                "docModel":"absent"
            }),
        )];
        let mut resolved = resolve_layers(
            &layers,
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );
        // Unknown fields are diagnosed during loading because pure layers have
        // already been schema-parsed; exercise that file-level pass directly.
        diagnose_unknown_fields(
            &serde_json::json!({"typo": true}),
            &source("settings.json"),
            &mut resolved.diagnostics,
        );
        for code in [
            "unknown_field",
            "active_model_not_found",
            "compact_model_not_found",
            "doc_model_not_found",
            "permission_conflict",
            "multiple_default_models",
            "environment_reference_missing",
        ] {
            assert!(
                resolved
                    .diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.code == code),
                "missing diagnostic {code}"
            );
        }
        assert!(resolved
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.source.is_some()));
    }

    #[test]
    fn debug_output_never_contains_resolved_credentials() {
        // **Validates: Requirements 6.6, 9.8, 11.1**
        let resolved = resolve_layers(
            &[layer(
                "secrets.json",
                serde_json::json!({
                    "env":{"PRIVATE_TOKEN":"environment-secret","ELEVENLABS_API_KEY":"eleven-secret"},
                    "models":[{
                        "name":"safe-model",
                        "baseUrl":"http://localhost",
                        "apiKey":"model-secret",
                        "default":true
                    }],
                    "docModel":{
                        "provider":"mistral_ocr",
                        "model":"doc",
                        "baseUrl":"http://localhost",
                        "apiKey":"doc-secret"
                    }
                }),
            )],
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );
        let output = format!("{resolved:?} {:?}", resolved.settings());
        for secret in [
            "eleven-secret",
            "environment-secret",
            "model-secret",
            "doc-secret",
        ] {
            assert!(!output.contains(secret), "debug output leaked {secret}");
        }
        assert!(output.contains("safe-model"));
        assert!(output.contains("[REDACTED]"));
    }

    #[test]
    fn pure_merge_is_deterministic_and_does_not_mutate_inputs() {
        for count in 0..32u32 {
            let layers: Vec<_> = (0..count)
                .map(|index| {
                    layer(
                        &format!("{index}.json"),
                        serde_json::json!({
                            "maxTurns": index + 1,
                            "permissions": {"allow": [format!("Tool{}", index % 5)]}
                        }),
                    )
                })
                .collect();
            let before: Vec<_> = layers
                .iter()
                .map(|layer| layer.settings.max_turns)
                .collect();
            let first = resolve_layers(
                &layers,
                &ConfigEnvironment::default(),
                Path::new("/project"),
            );
            let second = resolve_layers(
                &layers,
                &ConfigEnvironment::default(),
                Path::new("/project"),
            );
            assert_eq!(first.settings.max_turns, second.settings.max_turns);
            assert_eq!(
                first
                    .settings
                    .permissions
                    .as_ref()
                    .and_then(|p| p.allow.clone()),
                second
                    .settings
                    .permissions
                    .as_ref()
                    .and_then(|p| p.allow.clone())
            );
            assert_eq!(
                before,
                layers
                    .iter()
                    .map(|layer| layer.settings.max_turns)
                    .collect::<Vec<_>>()
            );
            assert_eq!(first.settings.max_turns, (count > 0).then_some(count));
        }
    }

    #[test]
    fn video_models_survive_layer_merging() {
        // Regression: videoModels was missing a branch in merge_settings_value,
        // so user-layer profiles were silently dropped when project layers
        // were merged on top (empty /api/video/models despite valid config).
        let user = layer(
            "user.json",
            serde_json::json!({
                "videoModels": [{
                    "name": "doubao-seedance-2-0-mini-260615",
                    "baseUrl": "https://ark.cn-beijing.volces.com",
                    "apiKey": "$ARK_PAY_KEY",
                    "default": true
                }]
            }),
        );
        let project = layer(
            "project.json",
            serde_json::json!({ "maxTurns": 64, "env":{"ARK_PAY_KEY":"fixture-key"} }),
        );
        let resolved = resolve_layers(
            &[user, project],
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );
        let profiles = resolved.video_models();
        let options = resolved.resolve_run(RunConfigOverrides::default()).options;
        assert_eq!(options.video_models.len(), 1);
        assert_eq!(options.video_models[0].api_key, "fixture-key");
        assert!(!format!("{:?}", options.video_models).contains("fixture-key"));
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, "doubao-seedance-2-0-mini-260615");
        assert_eq!(profiles[0].base_url, "https://ark.cn-beijing.volces.com");
    }

    #[test]
    fn dream_and_attachment_fields_survive_layer_merging() {
        // Regression: dreamEnabled / dreamIdleMinutes / attachmentConverter are
        // typed SettingsFile fields and known config fields, but were missing
        // branches in merge_settings_value — so a user/global layer value was
        // silently dropped once a project layer merged on top. That makes
        // `dreamEnabled: false` unable to disable the scheduler (it reads
        // `unwrap_or(true)`), and makes idle-minutes / converter overrides no-ops.
        let user = layer(
            "user.json",
            serde_json::json!({
                "dreamEnabled": false,
                "dreamIdleMinutes": 45,
                "attachmentConverter": "markitdown"
            }),
        );
        let project = layer("project.json", serde_json::json!({ "maxTurns": 64 }));
        let resolved = resolve_layers(
            &[user, project],
            &ConfigEnvironment::default(),
            Path::new("/project"),
        );
        assert_eq!(resolved.settings.dream_enabled, Some(false));
        assert_eq!(resolved.settings.dream_idle_minutes, Some(45));
        assert_eq!(
            resolved.settings.attachment_converter.as_deref(),
            Some("markitdown")
        );
    }

    #[test]
    fn config_layers_follow_documented_precedence() {
        let _guard = crate::TEST_ENV_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!("nonoclaw-resolved-{}", uuid::Uuid::new_v4()));
        let home = root.join("home");
        let cwd = root.join("project");
        std::fs::create_dir_all(cwd.join(".nonoclaw")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("settings.json"), r#"{"model":"user","permissions":{"allow":["Read"]},"mcpServers":{"shared":{"command":"user"}}}"#).unwrap();
        std::fs::write(
            cwd.join(".nonoclaw/settings.json"),
            r#"{"model":"project","permissions":{"allow":["Bash"]}}"#,
        )
        .unwrap();
        std::fs::write(
            cwd.join(".nonoclaw/settings.local.json"),
            r#"{"model":"local","permissions":{"deny":["Write"]}}"#,
        )
        .unwrap();
        let explicit = root.join("explicit.json");
        std::fs::write(&explicit, r#"{"model":"explicit","maxTurns":42,"models":[{"name":"explicit","baseUrl":"https://example","apiKey":"key"}]}"#).unwrap();
        std::fs::write(
            cwd.join(".nonoclaw/mcp.json"),
            r#"{"mcpServers":{"shared":{"command":"standalone"}}}"#,
        )
        .unwrap();
        let explicit_mcp = root.join("mcp.json");
        std::fs::write(
            &explicit_mcp,
            r#"{"mcpServers":{"shared":{"command":"explicit-mcp"}}}"#,
        )
        .unwrap();
        std::env::set_var("NONOCLAW_HOME", &home);
        let resolved = load_resolved_config(&cwd, Some(&explicit), Some(&explicit_mcp));
        std::env::remove_var("NONOCLAW_HOME");
        assert_eq!(resolved.active_model.value, "explicit");
        assert_eq!(resolved.settings.max_turns, Some(42));
        assert_eq!(
            resolved
                .mcp_servers
                .iter()
                .find(|server| server.name == "shared")
                .unwrap()
                .config
                .command,
            "explicit-mcp"
        );
        assert_eq!(
            resolved.source_for("model"),
            &[ConfigSource::ExplicitSettings { path: explicit }]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn executable_entries_merge_sibling_fields_with_field_sources() {
        let low = layer(
            "user.json",
            serde_json::json!({"executables":{"node":{"node":{"path":"/opt/node"}}}}),
        );
        let high = layer(
            "project.json",
            serde_json::json!({"executables":{"node":{"node":{"version":"20.11.1"}}}}),
        );
        let resolved = resolve_layers(
            &[low, high],
            &ConfigEnvironment::default(),
            Path::new("/workspace"),
        );
        let node = resolved
            .executable_settings()
            .and_then(|settings| settings.node.as_ref())
            .and_then(|group| group.node.as_ref())
            .unwrap();
        assert_eq!(node.path.as_deref(), Some("/opt/node"));
        assert_eq!(node.version.as_deref(), Some("20.11.1"));
        assert_eq!(
            resolved.source_for("executables.node.node.path")[0],
            source("user.json")
        );
        assert_eq!(
            resolved.source_for("executables.node.node.version")[0],
            source("project.json")
        );
    }

    #[test]
    fn apply_settings_env_exports_as_fallback() {
        // Use unlikely-to-collide keys and restore whatever was there.
        let key = "NONOCLAW_TEST_ENV_FALLBACK_KEY";
        let saved = std::env::var_os(key);
        unsafe { std::env::remove_var(key) };

        // No env block → no-op.
        apply_settings_env(&SettingsFile::default());
        assert!(std::env::var_os(key).is_none());

        // File value exported when unset; process value wins when set.
        let settings = serde_json::from_str::<SettingsFile>(&format!(
            r#"{{"env": {{"{key}": "from-file"}}}}"#
        ))
        .unwrap();
        apply_settings_env(&settings);
        assert_eq!(std::env::var(key).unwrap(), "from-file");

        unsafe { std::env::set_var(key, "from-process") };
        apply_settings_env(&settings);
        assert_eq!(std::env::var(key).unwrap(), "from-process");

        match saved {
            Some(v) => unsafe { std::env::set_var(key, v) },
            None => unsafe { std::env::remove_var(key) },
        }
    }

    #[test]
    fn capture_does_not_panic_on_non_utf8_env_name() {
        use std::os::unix::ffi::OsStrExt;
        let _guard = crate::TEST_ENV_LOCK.lock().unwrap();

        // A name that is not valid UTF-8 (unix-only). The old
        // `std::env::vars().collect()` panicked the whole `capture()` on this.
        let bytes: &[u8] = &[b'N', b'O', b'N', b'O', 0xff, b'X'];
        let bad_name = std::ffi::OsStr::from_bytes(bytes);
        unsafe { std::env::remove_var(bad_name) };
        unsafe { std::env::set_var(bad_name, "value") };

        // Must return (no panic) and still capture the normal variables.
        let captured = ConfigEnvironment::capture();
        assert!(
            captured.get("HOME").is_some() || captured.get("PATH").is_some(),
            "capture() should still contain ordinary UTF-8 variables"
        );

        unsafe { std::env::remove_var(bad_name) };
    }

    const PROXY_ENV_KEYS: &[&str] = &[
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
    ];

    struct ProxyEnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl ProxyEnvGuard {
        fn clear() -> Self {
            let saved = PROXY_ENV_KEYS
                .iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect();
            for key in PROXY_ENV_KEYS {
                std::env::remove_var(key);
            }
            Self { saved }
        }
    }

    impl Drop for ProxyEnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.saved {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    fn assert_direct() {
        for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] {
            assert!(std::env::var_os(key).is_none(), "{key} should be unset");
        }
    }

    #[test]
    fn apply_proxy_env_exports_proxy_variables() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap();
        let _env = ProxyEnvGuard::clear();

        // No proxy configured → no-op.
        let status = apply_proxy_env(&SettingsFile::default());
        assert_direct();
        assert_eq!(status.mode, "auto");
        assert!(!status.active);
        assert_eq!(status.probe, "none");
        assert_eq!(current_proxy_status(), status);

        // Empty / whitespace proxy is not exported, including in forced mode.
        for json in [
            r#"{"proxy":"","proxyMode":"on"}"#,
            r#"{"proxy":"   ","proxyMode":"auto"}"#,
        ] {
            let settings = serde_json::from_str::<SettingsFile>(json).unwrap();
            let status = apply_proxy_env(&settings);
            assert_direct();
            assert!(!status.active);
            assert_eq!(status.probe, "none");
        }

        // Invalid URL is not exported and does not crash.
        for json in [
            r#"{"proxy":"not a url","proxyMode":"auto"}"#,
            r#"{"proxy":"ftp://127.0.0.1:9","proxyMode":"on"}"#,
        ] {
            let settings = serde_json::from_str::<SettingsFile>(json).unwrap();
            let status = apply_proxy_env(&settings);
            assert_direct();
            assert!(!status.active);
            assert_eq!(status.probe, "invalid");
            assert!(status.message.contains("invalid"));
        }

        // `on` exports even when the proxy would fail a probe (TEST-NET, no listener).
        let started = std::time::Instant::now();
        let forced = serde_json::from_str::<SettingsFile>(
            r#"{"proxy":"http://203.0.113.1:9","proxyMode":"on"}"#,
        )
        .unwrap();
        let status = apply_proxy_env(&forced);
        assert!(
            started.elapsed() < PROXY_PROBE_TIMEOUT / 2,
            "proxyMode on must export without waiting for a probe"
        );
        assert_eq!(status.mode, "on");
        assert_eq!(status.probe, "skipped");
        assert!(status.active);
        assert_eq!(status.endpoint.as_deref(), Some("203.0.113.1:9"));
        assert!(status.message.contains("forcing"));
        assert_eq!(std::env::var("HTTP_PROXY").unwrap(), "http://203.0.113.1:9");
        assert_eq!(
            std::env::var("HTTPS_PROXY").unwrap(),
            "http://203.0.113.1:9"
        );
        assert_eq!(std::env::var("ALL_PROXY").unwrap(), "http://203.0.113.1:9");
        assert_eq!(
            std::env::var("NO_PROXY").unwrap(),
            "localhost,127.0.0.1,::1"
        );

        // Process-provided variables win over the settings file.
        std::env::set_var("HTTPS_PROXY", "http://corporate:3128");
        std::env::remove_var("HTTP_PROXY");
        std::env::remove_var("ALL_PROXY");
        let settings = serde_json::from_str::<SettingsFile>(
            r#"{"proxy":"http://127.0.0.1:20171","proxyMode":"on"}"#,
        )
        .unwrap();
        apply_proxy_env(&settings);
        assert_eq!(
            std::env::var("HTTPS_PROXY").unwrap(),
            "http://corporate:3128"
        );
        assert_eq!(
            std::env::var("HTTP_PROXY").unwrap(),
            "http://127.0.0.1:20171"
        );
        assert_eq!(
            std::env::var("ALL_PROXY").unwrap(),
            "http://127.0.0.1:20171"
        );
    }

    #[test]
    fn apply_proxy_env_off_does_not_export() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap();
        let _env = ProxyEnvGuard::clear();
        let settings = serde_json::from_str::<SettingsFile>(
            r#"{"proxy":"http://127.0.0.1:20171","proxyMode":"off"}"#,
        )
        .unwrap();
        let status = apply_proxy_env(&settings);
        assert_direct();
        assert_eq!(status.mode, "off");
        assert!(!status.active);
        assert_eq!(status.probe, "skipped");
        assert!(status.message.contains("not exported"));
    }

    #[test]
    fn apply_proxy_env_auto_exports_when_probe_succeeds() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap();
        let _env = ProxyEnvGuard::clear();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // Absent proxyMode is auto, so existing configs gain probe behavior.
        let settings = serde_json::from_str::<SettingsFile>(&format!(
            r#"{{"proxy":"http://127.0.0.1:{port}"}}"#
        ))
        .unwrap();
        let status = apply_proxy_env(&settings);
        assert_eq!(status.mode, "auto");
        assert_eq!(status.probe, "ok");
        assert!(status.active);
        assert_eq!(
            std::env::var("HTTP_PROXY").unwrap(),
            format!("http://127.0.0.1:{port}")
        );
        assert_eq!(
            std::env::var("HTTPS_PROXY").unwrap(),
            format!("http://127.0.0.1:{port}")
        );
        assert_eq!(
            std::env::var("ALL_PROXY").unwrap(),
            format!("http://127.0.0.1:{port}")
        );
        assert_eq!(
            std::env::var("NO_PROXY").unwrap(),
            "localhost,127.0.0.1,::1"
        );
        drop(listener);
    }

    #[test]
    fn apply_proxy_env_auto_skips_export_when_probe_fails() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap();
        let _env = ProxyEnvGuard::clear();
        let settings = serde_json::from_str::<SettingsFile>(
            r#"{"proxy":"http://127.0.0.1:1","proxyMode":"auto"}"#,
        )
        .unwrap();
        let status = apply_proxy_env(&settings);
        assert_direct();
        assert_eq!(status.mode, "auto");
        assert_eq!(status.probe, "failed");
        assert!(!status.active);
        assert!(status
            .message
            .contains("configured but not enabled (probe failed)"));
        assert!(!status.message.contains("http://"));

        // A preset process proxy is left alone; the dead settings proxy is not filled in.
        std::env::set_var("HTTPS_PROXY", "http://corporate:3128");
        let status = apply_proxy_env(&settings);
        assert_eq!(
            std::env::var("HTTPS_PROXY").unwrap(),
            "http://corporate:3128"
        );
        assert!(std::env::var_os("HTTP_PROXY").is_none());
        assert!(std::env::var_os("ALL_PROXY").is_none());
        assert!(status.active);
        assert_eq!(status.probe, "failed");
        assert!(status.message.contains("Process environment proxy"));
    }

    #[test]
    fn apply_proxy_env_status_redacts_proxy_userinfo() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap();
        let _env = ProxyEnvGuard::clear();
        let secret = "s3cret-proxy-pass";
        let settings = serde_json::from_str::<SettingsFile>(&format!(
            r#"{{"proxy":"http://user:{secret}@127.0.0.1:9","proxyMode":"on"}}"#
        ))
        .unwrap();
        let status = apply_proxy_env(&settings);
        assert_eq!(status.endpoint.as_deref(), Some("127.0.0.1:9"));
        assert!(!status.message.contains(secret));
        assert!(!format!("{status:?}").contains(secret));
        assert_eq!(
            std::env::var("HTTP_PROXY").unwrap(),
            format!("http://user:{secret}@127.0.0.1:9")
        );
    }

    #[test]
    fn unknown_proxy_mode_warns_and_layers_merge() {
        let resolved = resolve_layers(
            &[
                layer(
                    "base",
                    serde_json::json!({"proxy": "http://127.0.0.1:1", "proxyMode": "off"}),
                ),
                layer("over", serde_json::json!({"proxyMode": "on"})),
            ],
            &ConfigEnvironment::default(),
            Path::new("."),
        );
        assert_eq!(resolved.settings().proxy_mode.as_deref(), Some("on"));
        assert_eq!(
            resolved.settings().proxy.as_deref(),
            Some("http://127.0.0.1:1")
        );

        let unknown = resolve_layers(
            &[layer("mode", serde_json::json!({"proxyMode": "sometimes"}))],
            &ConfigEnvironment::default(),
            Path::new("."),
        );
        assert!(unknown.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "invalid_proxy_mode"
                && diagnostic.field.as_deref() == Some("proxyMode")
        }));
    }

    #[test]
    fn shared_http_client_observes_proxy_set_after_factory_new() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let proxy_url = format!("http://127.0.0.1:{port}");
        let (tx, rx) = std::sync::mpsc::channel();
        let accept = std::thread::spawn(move || {
            if listener.accept().is_ok() {
                let _ = tx.send(());
            }
        });

        let _lock = crate::TEST_ENV_LOCK.lock().unwrap();
        let _env = ProxyEnvGuard::clear();
        // Same order as startup: the factory exists before proxy env is applied,
        // and the shared client must not snapshot env until first use.
        let factory = nonoclaw_api::ClientFactory::new();
        std::env::set_var("HTTP_PROXY", &proxy_url);
        let client = factory.http_client();
        let request = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let _ = client
                    .get("http://203.0.113.1/nonoclaw-proxy-probe")
                    .send()
                    .await;
            });
        });

        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok(),
            "shared HTTP client was built before proxy env was applied"
        );
        accept.join().expect("proxy accept thread");
        request.join().expect("proxy request thread");
    }
}
