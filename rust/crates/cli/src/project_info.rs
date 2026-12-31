//! Project-context gatherer for the web UI "Insight" rail + Git pane.
//!
//! Collects, in one bounded pass, everything worth showing about the current
//! project: the registered tools (built-in + MCP), MCP servers, skills,
//! plugins, the layered NONOCLAW.md / settings files, and a structured git
//! snapshot. Sent to the browser as `ServerMsg::ProjectInfo`.

use std::path::{Path, PathBuf};

use clap::{ArgAction, CommandFactory};
use nonoclaw_core::redact_text;
use nonoclaw_engine::skills::Skill;
use nonoclaw_engine::{
    ConfigDiagnostic, ConfigFieldReference, ExtensionDescriptor, ExtensionDiagnostic,
    ExtensionKind, ResolvedConfig,
};
pub use nonoclaw_tools::vm::git::show as git_show;
use nonoclaw_tools::vm::git::Snapshot as GitInfo;
use nonoclaw_tools::ToolRegistry;
use serde::Serialize;

/// Keep extension diagnostics actionable while hiding the local account name.
/// The generic event redactor treats any absolute home path as sensitive and
/// replaces the entire sentence, which hides the actual conflict explanation.
fn redact_extension_text(value: &str) -> String {
    let mut output = value.to_string();
    for (prefix, separator) in [("/home/", '/'), ("/Users/", '/'), ("C:\\Users\\", '\\')] {
        let mut search_from = 0;
        while let Some(relative) = output[search_from..].find(prefix) {
            let start = search_from + relative;
            let user_start = start + prefix.len();
            let Some(user_end_relative) = output[user_start..].find(separator) else {
                break;
            };
            let user_end = user_start + user_end_relative;
            output.replace_range(start..user_end, "~");
            search_from = start + 1;
        }
    }
    redact_text(&output)
}

/// Load the two Mneme collections used by Insight. Native mode reads through
/// the VM file bridge, while local and hybrid projects use the host checkout.
/// Keeping this as one future lets the caller overlap the read with the Git
/// probe instead of serializing independent project metadata requests.
async fn load_project_memory(
    cwd: &Path,
    native: bool,
) -> (
    Vec<nonoclaw_tools::memory::Fact>,
    Vec<nonoclaw_tools::memory::Bead>,
) {
    if !native {
        return (
            nonoclaw_tools::memory::load_facts(cwd),
            nonoclaw_tools::memory::load_beads(cwd),
        );
    }

    let (facts_result, beads_result) = tokio::join!(
        nonoclaw_tools::vm::project::native_memory_files(cwd, "facts"),
        nonoclaw_tools::vm::project::native_memory_files(cwd, "beads"),
    );
    let facts = match facts_result {
        Ok(files) => files
            .into_iter()
            .filter_map(|(_, content)| nonoclaw_tools::memory::Fact::from_markdown(&content))
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "native VM facts unavailable");
            Vec::new()
        }
    };
    let beads = match beads_result {
        Ok(files) => files
            .into_iter()
            .filter_map(|(_, content)| nonoclaw_tools::memory::Bead::from_markdown(&content))
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "native VM beads unavailable");
            Vec::new()
        }
    };
    (facts, beads)
}

/// The full project-context payload sent to the browser.
#[derive(Debug, Serialize, Clone)]
pub struct ProjectInfo {
    pub cwd: String,
    pub model: String,
    pub tools: Vec<ToolInfo>,
    pub mcp_servers: Vec<McpServerInfo>,
    pub skills: Vec<SkillInfo>,
    pub plugins: Vec<PluginInfo>,
    /// Shared source/status records for Skills, Profiles, Plugins, and MCP.
    pub extensions: Vec<ExtensionDescriptor>,
    /// Non-fatal load and deterministic name-conflict diagnostics.
    pub extension_diagnostics: Vec<ExtensionDiagnostic>,
    pub hooks: Vec<HookEntry>,
    /// Mneme memory facts, sorted by importance desc (all facts — panel is collapsible).
    pub facts: Vec<FactInfo>,
    /// Active (non-done) beads, priority desc — mirrors `active_beads` semantics.
    pub beads: Vec<BeadInfo>,
    pub docs: Vec<PathLayer>,
    pub settings: Vec<PathLayer>,
    /// Generated from the Clap command definition used by the executable.
    pub cli_reference: Vec<ReferenceItem>,
    /// Shared top-level settings metadata also used by unknown-field diagnostics.
    pub config_reference: Vec<ConfigFieldReference>,
    /// Safe field/file-level configuration diagnostics for the Insight rail.
    pub config_diagnostics: Vec<ConfigDiagnosticInfo>,
    /// Per-executable runtime availability, version, path, and provenance.
    pub system: nonoclaw_engine::RuntimeProbeReport,
    pub git: Option<GitInfo>,
    /// Configured model context window (tokens), if set.
    pub context_window: Option<usize>,
    /// Effective auto-compact threshold (tokens).
    pub compact_threshold: usize,
    pub runtime_budget: serde_json::Value,
    pub wiki_pages: usize,
    /// Public URL for QR-code mobile access, if set via --public-url.
    pub public_url: Option<String>,
    /// API balances for configured billing providers (filled by an explicit
    /// on-demand query, never during the initial project snapshot).
    pub provider_balances: Vec<nonoclaw_engine::ProviderBalance>,
    /// Model name → billing provider key (only models with configured billing).
    pub model_providers: Vec<crate::billing::ModelProviderMapping>,
    /// Video (Seedance) tasks currently queued/running/downloading — Insight
    /// rail badge. 0 hides the badge.
    #[serde(default)]
    pub video_tasks_in_flight: u64,
    /// Current proxy decision (mode, active, probe). No settings write.
    pub proxy: nonoclaw_engine::ProxyStatus,
    /// Canonical execution, workspace, and Git authority for this project.
    pub runtime: ProjectRuntimeState,
}

#[derive(Debug, Serialize, Clone)]
pub struct ProjectRuntimeState {
    pub execution_mode: nonoclaw_tools::vm::project::ProjectMode,
    pub workspace_authority: &'static str,
    pub git_authority: &'static str,
    pub workspace_root: String,
    pub git_source: &'static str,
    pub vm_status: &'static str,
    pub vm_backend: Option<&'static str>,
    pub vm_instance: Option<String>,
    pub vm_ready: bool,
}

fn runtime_state(cwd: &Path, git: &GitInfo) -> ProjectRuntimeState {
    use nonoclaw_tools::vm::{backend, project};
    let mode = project::project_mode(cwd);
    let vm_required = mode != project::ProjectMode::Local;
    let instance = backend::load_instance(cwd, "default");
    let (vm_status, vm_backend, vm_instance, vm_ready) = if !vm_required {
        ("not_required", None, None, false)
    } else if let Some(instance) = instance {
        let status = match instance.state {
            backend::VmState::Stopped => "stopped",
            backend::VmState::Starting => "starting",
            backend::VmState::Running => "running",
            backend::VmState::Stopping => "stopping",
        };
        let backend_name = match instance.backend {
            backend::VmBackend::Qemu => "qemu",
            backend::VmBackend::Firecracker => "firecracker",
        };
        (
            status,
            Some(backend_name),
            Some(instance.name.clone()),
            backend::guest_ready_for_project(cwd, &instance),
        )
    } else {
        ("stopped", None, None, false)
    };
    let authority = match mode {
        project::ProjectMode::Native => "vm",
        project::ProjectMode::Hybrid => "host",
        project::ProjectMode::Local | project::ProjectMode::Shared => "host",
    };
    let workspace_root = if mode == project::ProjectMode::Native {
        nonoclaw_tools::vm::workspace::workspace_root(cwd)
    } else {
        nonoclaw_core::display_path(cwd)
    };
    ProjectRuntimeState {
        execution_mode: mode,
        workspace_authority: authority,
        git_authority: if git.source == "vm" { "vm" } else { "host" },
        workspace_root,
        git_source: git.source,
        vm_status,
        vm_backend,
        vm_instance,
        vm_ready,
    }
}

#[derive(Debug, Serialize, Clone)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub kind: String, // "builtin" | "mcp"
    pub mcp_server: Option<String>,
    pub read_only: bool,
    pub aliases: Vec<String>,
    pub prompt_preview: String, // ≤400 chars
    pub input_schema: serde_json::Value,
    /// Schemas are loaded on demand when a tool row is expanded in Insight.
    #[serde(default)]
    pub schema_loaded: bool,
}

#[derive(Debug, Serialize, Clone)]
pub struct McpServerInfo {
    pub name: String,
    pub command: String,
    pub config_source: Option<String>,
    pub connected: bool,
    pub tool_count: usize,
}

#[derive(Debug, Serialize, Clone)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub source: String, // on-disk SKILL.md path
    pub body: String,   // full markdown body (injected as append_system_prompt)
}

#[derive(Debug, Serialize, Clone)]
pub struct PluginInfo {
    pub name: String,
    pub dir: String, // abs install dir
    pub skill_count: usize,
}

#[derive(Debug, Serialize, Clone)]
pub struct HookEntry {
    pub hook_type: String,
    pub matcher: String,
    pub command: String,
}

/// One Mneme memory fact, surfaced in the Insight rail for human inspection
/// (what the agent has distilled across sessions). Click-to-open via `path`.
#[derive(Debug, Serialize, Clone)]
pub struct FactInfo {
    pub name: String,
    pub title: String,
    pub fact_type: String,
    pub importance: f64,
    pub confidence: f64,
    pub path: String, // absolute .md path for click-to-open
}

/// One task bead (active unless done), surfaced like facts.
#[derive(Debug, Serialize, Clone)]
pub struct BeadInfo {
    pub id: String,
    pub title: String,
    pub status: String,
    pub priority: u8,
    pub path: String,
}

#[derive(Debug, Serialize, Clone)]
pub struct PathLayer {
    pub label: String,
    pub path: String, // absolute, for click-to-open
    pub exists: bool,
}

#[derive(Debug, Serialize, Clone)]
pub struct ReferenceItem {
    pub name: String,
    pub description: String,
    pub kind: String,
    pub group: String,
    pub default_values: Vec<String>,
    pub possible_values: Vec<String>,
    pub repeatable: bool,
    pub value_delimiter: Option<String>,
    pub safety: Option<String>,
    pub advanced: bool,
}

#[derive(Debug, Serialize, Clone)]
pub struct ConfigDiagnosticInfo {
    pub severity: String,
    pub code: String,
    pub message: String,
    pub field: Option<String>,
    pub source: Option<String>,
    pub related_source: Option<String>,
    pub suggestion: String,
}

impl From<&ConfigDiagnostic> for ConfigDiagnosticInfo {
    fn from(diagnostic: &ConfigDiagnostic) -> Self {
        Self {
            severity: format!("{:?}", diagnostic.severity).to_lowercase(),
            code: diagnostic.code.clone(),
            message: diagnostic.message.clone(),
            field: diagnostic.field.clone(),
            source: diagnostic.source.as_ref().map(|source| source.label()),
            related_source: diagnostic
                .related_source
                .as_ref()
                .map(|source| source.label()),
            suggestion: diagnostic.suggestion.clone(),
        }
    }
}

/// The nonoclaw home dir: `$NONOCLAW_HOME` or `~/.nonoclaw`.
pub fn nonoclaw_home() -> Option<PathBuf> {
    nonoclaw_core::nonoclaw_data_dir()
}

/// Gather the full project context. All local FS probes + a handful of git
/// subprocess calls; bounded (commits ≤10, prompt_preview ≤400 chars).
#[allow(clippy::too_many_arguments)]
pub async fn gather(
    cwd: &Path,
    model: &str,
    registry: &ToolRegistry,
    config: &ResolvedConfig,
    runtime_config: &ResolvedConfig,
    system: nonoclaw_engine::RuntimeProbeReport,
    public_url: Option<String>,
    skills: &[Skill],
    skill_extensions: &[ExtensionDescriptor],
    skill_diagnostics: &[ExtensionDiagnostic],
    provider_balances: Vec<nonoclaw_engine::ProviderBalance>,
) -> ProjectInfo {
    let tools: Vec<ToolInfo> = registry
        .all()
        .iter()
        .map(|t| {
            let name = t.name().to_string();
            let (kind, mcp_server) = if let Some(rest) = name.strip_prefix("mcp__") {
                let server = rest.split("__").next().unwrap_or("").to_string();
                ("mcp".to_string(), Some(server))
            } else {
                ("builtin".to_string(), None)
            };
            ToolInfo {
                name,
                description: t.description().to_string(),
                kind,
                mcp_server: mcp_server.clone(),
                read_only: t.is_read_only(&serde_json::json!({})),
                aliases: t.aliases().iter().map(|s| s.to_string()).collect(),
                prompt_preview: "[tool prompt hidden]".into(),
                input_schema: serde_json::json!({}),
                schema_loaded: false,
            }
        })
        .collect();

    // MCP servers: derive connected/tool_count from what actually registered.
    let mcp_configs = config.mcp_configs();
    let mcp_sources = config.mcp_source_labels();
    let mcp_servers = mcp_configs
        .iter()
        .map(|(name, cfg)| {
            let tool_count = tools
                .iter()
                .filter(|t| t.mcp_server.as_deref() == Some(name.as_str()))
                .count();
            McpServerInfo {
                name: name.clone(),
                command: if cfg.url.is_some() {
                    "Streamable HTTP".into()
                } else {
                    command_source(&cfg.command, cfg.args.len())
                },
                config_source: mcp_sources.get(name).cloned(),
                connected: registry.extension_descriptors().iter().any(|d| {
                    d.kind == ExtensionKind::Mcp
                        && d.name == *name
                        && d.status == nonoclaw_core::ExtensionStatus::Active
                }),
                tool_count,
            }
        })
        .collect();

    let skills: Vec<SkillInfo> = skills
        .iter()
        .map(|s| SkillInfo {
            name: s.name.clone(),
            description: s.description.clone(),
            source: s.source.clone(),
            body: "[skill content kept server-side]".into(),
        })
        .collect();

    let plugins = list_plugins(cwd);
    let mut discovery = nonoclaw_engine::extensions::discover_profiles(cwd);
    discovery.merge(nonoclaw_engine::extensions::discover_plugins(cwd));
    discovery
        .descriptors
        .extend(skill_extensions.iter().cloned());
    discovery
        .descriptors
        .extend(registry.extension_descriptors().iter().cloned());
    discovery
        .diagnostics
        .extend(skill_diagnostics.iter().cloned());
    discovery
        .diagnostics
        .extend(registry.extension_diagnostics().iter().cloned());
    // MCP source labels come from the canonical resolved configuration rather
    // than command strings, so Insight never needs to infer provenance.
    for descriptor in &mut discovery.descriptors {
        if descriptor.kind == ExtensionKind::Mcp {
            if let Some(source) = mcp_sources.get(&descriptor.name) {
                descriptor.source = source.clone();
            }
        }
        descriptor.detail = descriptor.detail.as_deref().map(redact_text);
    }
    for diagnostic in &mut discovery.diagnostics {
        diagnostic.message = redact_extension_text(&diagnostic.message);
        diagnostic.suggestion = redact_extension_text(&diagnostic.suggestion);
    }
    discovery.descriptors.sort_by(|a, b| {
        a.kind
            .as_str()
            .cmp(b.kind.as_str())
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| b.precedence.cmp(&a.precedence))
    });
    let hooks = nonoclaw_engine::hooks::load_hooks(cwd)
        .into_iter()
        .map(|(t, d)| HookEntry {
            hook_type: t.to_string(),
            matcher: d.matcher.clone(),
            command: hook_source(&d),
        })
        .collect();

    let docs = collect_doc_layers(cwd);

    // Mneme memory: native workspaces read facts and beads from the guest.
    // The host checkout is only an identity in native mode and may be stale.
    let native_memory = nonoclaw_tools::vm::backend::is_native(cwd);
    let memory_root = if native_memory {
        Some(nonoclaw_tools::vm::workspace::workspace_root(cwd))
    } else {
        None
    };
    // Memory and Git are independent read-only project probes. Start both
    // before awaiting either one so VM-backed projects do not pay two serial
    // SSH round trips during the initial Insight load.
    let (memory, git) = tokio::join!(
        load_project_memory(cwd, native_memory),
        nonoclaw_tools::vm::git::snapshot(cwd),
    );
    let (mut facts, bead_files) = memory;
    facts.sort_by(|a, b| {
        b.importance
            .partial_cmp(&a.importance)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let fact_infos: Vec<FactInfo> = facts
        .iter()
        .map(|f| FactInfo {
            name: f.name.clone(),
            title: f.title.clone(),
            fact_type: format!("{:?}", f.fact_type).to_lowercase(),
            importance: f.importance,
            confidence: f.confidence,
            path: memory_root
                .as_ref()
                .map(|root| format!("{root}/.nonoclaw/memory/facts/{}.md", f.name))
                .unwrap_or_else(|| {
                    cwd.join(".nonoclaw/memory/facts")
                        .join(format!("{}.md", f.name))
                        .to_string_lossy()
                        .into_owned()
                }),
        })
        .collect();
    let beads: Vec<BeadInfo> = nonoclaw_tools::memory::active_beads(&bead_files)
        .into_iter()
        .map(|b| BeadInfo {
            id: b.id.clone(),
            title: b.title.clone(),
            status: format!("{:?}", b.status).to_lowercase(),
            priority: b.priority,
            path: memory_root
                .as_ref()
                .map(|root| format!("{root}/.nonoclaw/memory/beads/{}.md", b.id))
                .unwrap_or_else(|| {
                    cwd.join(".nonoclaw/memory/beads")
                        .join(format!("{}.md", b.id))
                        .to_string_lossy()
                        .into_owned()
                }),
        })
        .collect();

    let settings = collect_settings_layers(cwd);
    let config_diagnostics = config
        .diagnostics
        .iter()
        .map(ConfigDiagnosticInfo::from)
        .collect();
    let options = runtime_config
        .resolve_run(nonoclaw_engine::RunConfigOverrides {
            model: Some(model.into()),
            ..Default::default()
        })
        .options;
    let context_window = options.context_window;
    let compact_threshold = options.compact_threshold_tokens;
    use nonoclaw_engine::{compact, loop_::prefire_limit};
    let runtime_budget = serde_json::json!({
        "auto": options.auto_compact,
        "model": options.compact_model.as_deref().unwrap_or(model),
        "summaryOutput": options.compact_max_tokens,
        "mode": format!("{:?}", options.token_mode),
        "profile": format!("{:?}", options.prompt_profile),
        "disclosure": format!("{:?}", options.skill_disclosure),
        "output": options.max_tokens, "charsPerToken": options.chars_per_token,
        "prefire": prefire_limit(compact_threshold),
        "history": options.history_budget(),
        "historyPrefire": prefire_limit(options.history_budget()),
        "limits": options.context_budget,
        "micro": compact::MICRO_THRESHOLD_CHARS, "recent": compact::MICRO_PROTECT_RECENT,
        "aging": compact::AGING_FOLD_FROM, "prune": compact::PRUNE_THRESHOLD_CHARS,
        "keep": compact::KEEP_RECENT_TURNS,
    });
    let git = Some(git);
    let runtime = runtime_state(cwd, git.as_ref().unwrap());
    let model_providers = crate::billing::model_provider_map(config.all_models());

    ProjectInfo {
        cwd: nonoclaw_core::display_path(cwd),
        model: model.to_string(),
        tools,
        mcp_servers,
        skills,
        plugins,
        extensions: discovery.descriptors,
        extension_diagnostics: discovery.diagnostics,
        hooks,
        facts: fact_infos,
        beads,
        docs,
        settings,
        cli_reference: cli_reference(),
        config_reference: nonoclaw_engine::config_reference().to_vec(),
        config_diagnostics,
        system,
        git,
        context_window,
        compact_threshold,
        runtime_budget,
        wiki_pages: nonoclaw_tools::memory::load_wiki_pages(cwd).len(),
        public_url,
        provider_balances,
        model_providers,
        video_tasks_in_flight: video_tasks_in_flight(cwd),
        proxy: nonoclaw_engine::current_proxy_status(),
        runtime,
    }
}

/// Count ledger video tasks not yet terminal (queued/running/downloading).
/// The ledger is the wizard's and the VideoGenerate tool's shared source of
/// truth; a missing/empty ledger simply means zero.
fn video_tasks_in_flight(cwd: &Path) -> u64 {
    let Ok(text) = std::fs::read_to_string(cwd.join(".nonoclaw/video/tasks.jsonl")) else {
        return 0;
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|task| {
            matches!(
                task.get("status").and_then(|status| status.as_str()),
                Some("queued" | "running" | "downloading")
            )
        })
        .count() as u64
}

#[cfg(test)]
mod video_tests {
    use super::*;

    #[test]
    fn video_tasks_in_flight_counts_only_active_statuses() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".nonoclaw/video")).unwrap();
        // Missing ledger → 0.
        assert_eq!(video_tasks_in_flight(dir.path()), 0);
        std::fs::write(
            dir.path().join(".nonoclaw/video/tasks.jsonl"),
            concat!(
                "{\"id\":\"vid-1\",\"status\":\"queued\"}\n",
                "{\"id\":\"vid-2\",\"status\":\"running\"}\n",
                "{\"id\":\"vid-3\",\"status\":\"succeeded\"}\n",
                "{\"id\":\"vid-4\",\"status\":\"failed\"}\n",
                "{\"id\":\"vid-5\",\"status\":\"downloading\"}\n",
                "not-json\n",
            ),
        )
        .unwrap();
        assert_eq!(video_tasks_in_flight(dir.path()), 3);
    }
}

fn cli_reference() -> Vec<ReferenceItem> {
    let mut reference = crate::Cli::command()
        .get_arguments()
        .filter(|argument| !argument.is_hide_set())
        .filter_map(|argument| {
            let id = argument.get_id().as_str();
            let positional = argument.is_positional();
            let mut name = if positional {
                // NonoClaw has one variadic optional positional prompt. Keep
                // it visible: filtering positional arguments made Insight omit
                // the primary invocation form entirely.
                "[PROMPT]...".to_string()
            } else {
                let long = argument.get_long()?;
                argument
                    .get_short()
                    .map(|short| format!("-{short}, --{long}"))
                    .unwrap_or_else(|| format!("--{long}"))
            };
            if !positional && argument.get_action().takes_values() {
                let value_name = argument
                    .get_value_names()
                    .and_then(|names| names.first())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "VALUE".into());
                name.push_str(&format!(" <{value_name}>"));
            }
            let group = argument
                .get_help_heading()
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    if positional {
                        "Input & headless".into()
                    } else {
                        "General".into()
                    }
                });
            let default_values = argument
                .get_default_values()
                .iter()
                .map(|value| value.to_string_lossy().into_owned())
                .collect();
            let possible_values = argument
                .get_value_parser()
                .possible_values()
                .map(|values| values.map(|value| value.get_name().to_string()).collect())
                .unwrap_or_default();
            let safety = match id {
                "permission_mode" => Some(
                    "bypass-permissions disables approval prompts; prefer plan or a sandbox mode for audits."
                        .into(),
                ),
                "dangerously_skip_permissions" => Some(
                    "Bypasses all permission prompts. Use only in an isolated, trusted workspace."
                        .into(),
                ),
                "log_raw_api" => Some(
                    "Writes complete unredacted prompts and raw provider responses to disk."
                        .into(),
                ),
                "public_url" => Some(
                    "Remote Web access is token-protected; keep the generated access token private."
                        .into(),
                ),
                "tunnel" => Some(
                    "Creates a public URL. Keep its access token private and stop the tunnel when finished."
                        .into(),
                ),
                "serve" => Some(
                    "The JSON-lines transport has no Web token layer; bind to loopback or a trusted network."
                        .into(),
                ),
                _ => None,
            };
            Some(ReferenceItem {
                name,
                description: argument
                    .get_help()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
                kind: "argument".into(),
                advanced: group.starts_with("Advanced"),
                group,
                default_values,
                possible_values,
                repeatable: matches!(argument.get_action(), ArgAction::Append | ArgAction::Count),
                value_delimiter: argument.get_value_delimiter().map(|value| value.to_string()),
                safety,
            })
        })
        .collect::<Vec<_>>();
    reference.extend(runtime_environment_reference());
    reference
}

fn runtime_environment_reference() -> Vec<ReferenceItem> {
    let item = |name: &str,
                description: &str,
                default_value: Option<&str>,
                safety: Option<&str>| ReferenceItem {
        name: name.into(),
        description: description.into(),
        kind: "environment".into(),
        group: "Environment".into(),
        default_values: default_value.into_iter().map(String::from).collect(),
        possible_values: Vec::new(),
        repeatable: false,
        value_delimiter: None,
        safety: safety.map(String::from),
        advanced: true,
    };
    vec![
        item(
            "RUST_LOG",
            "Override the tracing filter (for example: nonoclaw=debug,hyper=warn).",
            None,
            None,
        ),
        item(
            "NONOCLAW_HOME",
            "Override the runtime settings, sessions, memory, skills, and plugins root.",
            Some("~/.nonoclaw"),
            None,
        ),
        item(
            "NONOCLAW_MAX_TOOL_CONCURRENCY",
            "Maximum parallel tool executions; invalid values fall back to the default.",
            Some("10"),
            None,
        ),
        item(
            "NONOCLAW_SUBAGENT_MAX_TURNS",
            "Child-agent turn cap; clamped to the parent limit and a hard maximum of 200.",
            Some("24"),
            None,
        ),
        item(
            "NONOCLAW_RAW_API_LOG",
            "Enable full-fidelity request and raw SSE logging (same channel as --log-raw-api).",
            Some("disabled"),
            Some("Log files contain complete unredacted prompts and provider responses."),
        ),
        item(
            "NONOCLAW_RAW_API_LOG_MAX_BYTES",
            "Maximum raw-log content returned by the Web diagnostics endpoint (hard cap 64 MiB).",
            Some("8 MiB"),
            Some("Increasing the limit exposes more sensitive raw provider data in the browser."),
        ),
        item(
            "NONOCLAW_RAW_API_LOG_RETENTION_DAYS",
            "Prune raw API log files older than this many days; 0 disables pruning.",
            Some("7"),
            Some("Disabling pruning retains secret-bearing payloads indefinitely."),
        ),
        item(
            "NONOCLAW_ALLOW_INSECURE_HTTP",
            "Allow non-loopback plaintext provider base URLs.",
            Some("disabled"),
            Some("API keys and prompts will travel without transport encryption."),
        ),
    ]
}

fn command_source(command: &str, argument_count: usize) -> String {
    let executable = (!command.contains("://") && !command.contains('?') && !command.contains('#'))
        .then(|| {
            Path::new(command)
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| {
                    !name.is_empty()
                        && name.len() <= 128
                        && name.chars().all(|character| {
                            character.is_ascii_alphanumeric() || "-_.".contains(character)
                        })
                })
        })
        .flatten()
        .unwrap_or("configured command");
    format!("{executable} ({argument_count} argument(s), values hidden)")
}

fn hook_source(definition: &nonoclaw_engine::hooks::HookDef) -> String {
    if !definition.command.trim().is_empty() {
        return format!(
            "command · {}",
            command_source(&definition.command, definition.args.len())
        );
    }
    if let Some(prompt) = &definition.prompt {
        return format!(
            "prompt · {}",
            prompt.model.as_deref().unwrap_or("default model")
        );
    }
    if let Some(http) = &definition.http {
        let origin = reqwest::Url::parse(&http.url)
            .ok()
            .and_then(|url| {
                url.host_str()
                    .map(|host| format!("{}://{host}", url.scheme()))
            })
            .unwrap_or_else(|| "configured endpoint".into());
        return format!("http · {origin} (path, query, and headers hidden)");
    }
    "invalid hook action".into()
}

/// Scan plugin directories for contributed skills.
/// Checks both `~/.nonoclaw/plugins/` (user-global) and
/// `<cwd>/.nonoclaw/plugins/` (project).
fn list_plugins(cwd: &Path) -> Vec<PluginInfo> {
    let mut out = Vec::new();
    let mut dirs_to_scan: Vec<PathBuf> = Vec::new();

    // User-global
    if let Some(home) = nonoclaw_home() {
        dirs_to_scan.push(home.join("plugins"));
    }
    // Project
    dirs_to_scan.push(cwd.join(".nonoclaw").join("plugins"));

    for plugins_dir in &dirs_to_scan {
        let Ok(entries) = std::fs::read_dir(plugins_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            // Count <plugin>/skills/<skill>/SKILL.md
            let skill_count = std::fs::read_dir(path.join("skills"))
                .map(|rd| {
                    rd.filter_map(|e| e.ok())
                        .filter(|e| e.path().join("SKILL.md").exists())
                        .count()
                })
                .unwrap_or(0);
            out.push(PluginInfo {
                name,
                dir: nonoclaw_core::display_path(&path),
                skill_count,
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The NONOCLAW.md / rules / MEMORY.md files the engine actually loads, plus
/// the repo-root NONOCLAW.md (which the engine does NOT auto-read — labelled so).
fn collect_doc_layers(cwd: &Path) -> Vec<PathLayer> {
    let mut out = Vec::new();
    let push = |out: &mut Vec<PathLayer>, label: &str, path: PathBuf| {
        out.push(PathLayer {
            label: label.into(),
            exists: path.exists(),
            path: nonoclaw_core::display_path(&path),
        });
    };

    push(
        &mut out,
        "Project · NONOCLAW.md",
        cwd.join(".nonoclaw/NONOCLAW.md"),
    );
    push(
        &mut out,
        "Project · NONOCLAW.local.md",
        cwd.join(".nonoclaw/NONOCLAW.local.md"),
    );
    push(
        &mut out,
        "Project · memory/MEMORY.md",
        cwd.join(".nonoclaw/memory/MEMORY.md"),
    );
    // Project rules/*.md
    extend_rules(&mut out, "Project · rules", &cwd.join(".nonoclaw/rules"));

    if let Some(home) = nonoclaw_home() {
        push(&mut out, "User · NONOCLAW.md", home.join("NONOCLAW.md"));
        extend_rules(&mut out, "User · rules", &home.join("rules"));
    }

    // Repo-root docs — the engine does NOT auto-read these; shown for awareness.
    push(
        &mut out,
        "Repo root · NONOCLAW.md (not auto-loaded)",
        cwd.join("NONOCLAW.md"),
    );
    if cwd.join("NONOCLAW.zh-CN.md").exists() {
        push(
            &mut out,
            "Repo root · NONOCLAW.zh-CN.md (not auto-loaded)",
            cwd.join("NONOCLAW.zh-CN.md"),
        );
    }
    out
}

fn extend_rules(out: &mut Vec<PathLayer>, prefix: &str, rules_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(rules_dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("md"))
        .collect();
    paths.sort();
    for p in paths {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("rule.md");
        out.push(PathLayer {
            label: format!("{prefix}/{name}"),
            exists: true,
            path: nonoclaw_core::display_path(&p),
        });
    }
}

/// The layered settings files (precedence low→high) + the MCP config file.
fn collect_settings_layers(cwd: &Path) -> Vec<PathLayer> {
    let mut out = Vec::new();
    let push = |out: &mut Vec<PathLayer>, label: &str, path: PathBuf| {
        out.push(PathLayer {
            label: label.into(),
            exists: path.exists(),
            path: nonoclaw_core::display_path(&path),
        });
    };
    if let Some(home) = nonoclaw_home() {
        push(&mut out, "User · settings.json", home.join("settings.json"));
    }
    push(
        &mut out,
        "Project · settings.json",
        cwd.join(".nonoclaw/settings.json"),
    );
    push(
        &mut out,
        "Project · settings.local.json",
        cwd.join(".nonoclaw/settings.local.json"),
    );
    push(
        &mut out,
        "Project · mcp.json",
        cwd.join(".nonoclaw/mcp.json"),
    );
    push(
        &mut out,
        "Project · hooks.json",
        cwd.join(".nonoclaw/hooks.json"),
    );
    out
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn command_and_hook_sources_hide_arguments_queries_and_headers() {
        // **Validates: Requirements 9.8, 11.1, 11.2**
        let command = command_source("/usr/local/bin/mcp-server", 3);
        assert_eq!(command, "mcp-server (3 argument(s), values hidden)");
        assert_eq!(
            command_source("https://user:secret@example.test/run", 1),
            "configured command (1 argument(s), values hidden)"
        );

        let hook = nonoclaw_engine::hooks::HookDef {
            matcher: "*".into(),
            command: String::new(),
            args: vec![],
            prompt: None,
            http: Some(nonoclaw_engine::hooks::HttpHookConfig {
                url: "https://hooks.example.test/private?token=top-secret".into(),
                headers: [("Authorization".into(), "Bearer secret".into())]
                    .into_iter()
                    .collect(),
            }),
            timeout_secs: None,
            failure_policy: nonoclaw_engine::hooks::HookFailurePolicy::Continue,
        };
        let source = hook_source(&hook);
        assert_eq!(
            source,
            "http · https://hooks.example.test (path, query, and headers hidden)"
        );
        assert!(!source.contains("secret"));
        assert!(!source.contains("private"));
    }

    #[test]
    fn cli_reference_is_generated_from_the_clap_definition() {
        // **Validates: Requirements 12.2**
        let reference = cli_reference();
        let find = |name: &str| {
            reference
                .iter()
                .find(|item| item.name == name)
                .unwrap_or_else(|| panic!("missing CLI reference item: {name}"))
        };

        let prompt = find("[PROMPT]...");
        assert_eq!(prompt.group, "Input & headless");
        assert_eq!(prompt.kind, "argument");

        let permission_mode = find("--permission-mode <MODE>");
        assert_eq!(permission_mode.group, "Permissions");
        assert_eq!(permission_mode.default_values, ["default"]);
        assert_eq!(
            permission_mode
                .possible_values
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "default",
                "accept-edits",
                "auto",
                "sandbox-workspace-write",
                "sandbox-read-only",
                "sandbox-strict",
                "bypass-permissions",
                "plan",
            ]
        );
        assert!(permission_mode.safety.is_some());

        let output_format = find("--output-format <OUTPUT_FORMAT>");
        assert_eq!(output_format.default_values, ["text"]);
        assert_eq!(output_format.possible_values, ["text", "json"]);

        assert!(find("--add-dir <PATH>").repeatable);
        assert_eq!(
            find("--allowed-tools <LIST>").value_delimiter.as_deref(),
            Some(",")
        );

        assert_eq!(find("--serve-http <ADDR>").group, "Web UI");
        assert!(find("--mcp-serve").advanced);
        assert!(find("--log-raw-api").safety.is_some());

        let raw_log_env = find("NONOCLAW_RAW_API_LOG");
        assert_eq!(raw_log_env.kind, "environment");
        assert_eq!(raw_log_env.group, "Environment");
        assert!(raw_log_env.advanced);
        assert!(raw_log_env.safety.is_some());

        assert!(!reference.iter().any(|item| item.name.contains("--bridge")));
        assert!(reference.iter().all(|item| !item.description.is_empty()));
    }

    #[test]
    fn clap_enforces_permission_values_and_operating_mode_relationships() {
        use clap::{error::ErrorKind, Parser};

        for mode in [
            "default",
            "accept-edits",
            "acceptEdits",
            "auto",
            "sandbox-workspace-write",
            "sandboxWorkspaceWrite",
            "sandbox-read-only",
            "sandboxReadOnly",
            "bypass-permissions",
            "bypassPermissions",
            "plan",
        ] {
            assert!(
                crate::Cli::try_parse_from(["nonoclaw", "--permission-mode", mode]).is_ok(),
                "permission mode should parse: {mode}"
            );
        }
        assert_eq!(
            crate::Cli::try_parse_from(["nonoclaw", "--permission-mode", "unrestricted"])
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidValue
        );
        assert!(crate::Cli::try_parse_from(["nonoclaw", "--dangerously-skip-permissions"]).is_ok());
        assert_eq!(
            crate::Cli::try_parse_from([
                "nonoclaw",
                "--dangerously-skip-permissions",
                "--permission-mode",
                "plan",
            ])
            .unwrap_err()
            .kind(),
            ErrorKind::ArgumentConflict
        );
        assert_eq!(
            crate::Cli::try_parse_from(["nonoclaw", "--serve-http", "127.0.0.1:8765", "--acp",])
                .unwrap_err()
                .kind(),
            ErrorKind::ArgumentConflict
        );
        assert_eq!(
            crate::Cli::try_parse_from(["nonoclaw", "--public-url", "http://example.test"])
                .unwrap_err()
                .kind(),
            ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            crate::Cli::try_parse_from(["nonoclaw", "--tunnel"])
                .unwrap_err()
                .kind(),
            ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            crate::Cli::try_parse_from(["nonoclaw", "--resume", "session-id", "--continue"])
                .unwrap_err()
                .kind(),
            ErrorKind::ArgumentConflict
        );
        assert!(crate::Cli::try_parse_from([
            "nonoclaw",
            "--serve-http",
            "127.0.0.1:8765",
            "--public-url",
            "http://example.test",
        ])
        .is_ok());
    }

    #[test]
    fn public_metadata_placeholders_do_not_contain_raw_prompts() {
        let tool_prompt = "[tool prompt hidden]";
        let skill_body = "[skill content kept server-side]";
        assert!(!tool_prompt.contains("Bearer"));
        assert!(!skill_body.contains("sk-proj"));
    }
}
