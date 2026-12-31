//! System-prompt assembly. The full Claude Code system prompt is built from many
//! fragments across `src/` and is not present verbatim in this extraction; this
//! module assembles a faithful *functional* equivalent: identity + environment +
//! tool guidance + NONOCLAW.md + memory.

use std::sync::{Arc, RwLock};

use nonoclaw_api::SystemBlock;
use nonoclaw_core::CacheControl;

use crate::context::{SystemContext, UserContext};
use crate::skills::{SkillDisclosure, SkillsManager};

/// Which sections of the system prompt to include. `Full` reproduces the
/// pre-refactor `BASE` prompt byte-for-byte (verified by test). `Minimal`
/// keeps identity + safety + task-completion. `Ultra` uses a purpose-built,
/// compact agent contract and removes redundant tool prose. `Custom` lets
/// callers pick an explicit set of section names.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PromptProfile {
    Full,
    Minimal,
    Ultra,
    /// Compact instructions and on-demand tool discovery for coding tasks.
    #[default]
    Lean,
    Custom(std::collections::HashSet<String>),
}

impl PromptProfile {
    /// Parse from a validated settings string. Unknown values retain the
    /// backwards-compatible `Full` fallback.
    pub fn parse(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "minimal" => Self::Minimal,
            "ultra" => Self::Ultra,
            "lean" => Self::Lean,
            _ => Self::Full,
        }
    }

    fn includes(&self, section: &str) -> bool {
        match self {
            Self::Full => true,
            Self::Minimal => matches!(section, "identity" | "safety" | "task_completion"),
            Self::Ultra | Self::Lean => false,
            Self::Custom(set) => set.contains(section),
        }
    }

    fn uses_compact_prompt(&self) -> bool {
        matches!(self, Self::Ultra | Self::Lean)
    }
}

/// Sections that can be toggled via [`PromptProfile::Custom`]. Order here is
/// the canonical composition order — do not reorder without a snapshot test
/// update.
pub struct SystemPromptSections;

impl SystemPromptSections {
    pub const NAMES: &'static [&'static str] = &[
        "identity",
        "code_quality",
        "safety",
        "failure_modes",
        "parallelism",
        "dependencies",
        "memory_guide",
        "wiki_guide",
        "diagram_guide",
        "task_completion",
    ];

    fn lookup(name: &str) -> Option<&'static str> {
        match name {
            "identity" => Some(IDENTITY),
            "code_quality" => Some(CODE_QUALITY),
            "safety" => Some(SAFETY),
            "failure_modes" => Some(FAILURE_MODES),
            "parallelism" => Some(PARALLELISM),
            "dependencies" => Some(DEPENDENCIES),
            "memory_guide" => Some(MEMORY_GUIDE),
            "wiki_guide" => Some(WIKI_GUIDE),
            "diagram_guide" => Some(DIAGRAM_GUIDE),
            "task_completion" => Some(TASK_COMPLETION),
            _ => None,
        }
    }
}

/// Compose the BASE-equivalent prompt body from the section constants,
/// honouring the given profile. Sections are joined with a blank line in
/// the canonical order from [`SystemPromptSections::NAMES`].
pub fn build_system_prompt_sections(profile: &PromptProfile) -> String {
    if profile.uses_compact_prompt() {
        return ULTRA_BASE.to_string();
    }
    let mut out = String::new();
    let mut first = true;
    for name in SystemPromptSections::NAMES {
        if !profile.includes(name) {
            continue;
        }
        if let Some(text) = SystemPromptSections::lookup(name) {
            if !first {
                out.push_str("\n\n");
            }
            out.push_str(text);
            first = false;
        }
    }
    out
}

const PLATFORM_HINT: &str = {
    #[cfg(target_os = "windows")]
    {
        "Windows"
    }
    #[cfg(target_os = "macos")]
    {
        "macOS"
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        "Linux"
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
    {
        "unknown"
    }
};

/// One tool's contribution to the system prompt. Assembled by the engine from
/// the `Tool` trait so prompt assembly does not need to know the trait's
/// shape (which would introduce a circular dep between engine and tools).
#[derive(Debug, Clone)]
pub struct ToolPromptEntry {
    pub name: String,
    /// Full prompt body (unused by the system prompt — kept for parity with
    /// the legacy tuple shape; the schema description carries the details).
    #[allow(dead_code)]
    pub prompt: String,
    /// One-line snippet shown in the Available Tools list.
    pub snippet: String,
    /// Tool-registered behaviour guidelines, de-duplicated and appended to
    /// Block 1 after the static TOOL_GUIDANCE.
    pub guidelines: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptBudgetBreakdown {
    pub components: Vec<(String, usize)>,
}

impl PromptBudgetBreakdown {
    fn push(&mut self, name: &str, text: &str) {
        let chars = text.chars().count();
        if chars > 0 {
            self.components.push((name.to_string(), chars));
        }
    }
}

/// Hard character limits applied at prompt serialization boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptBuildLimits {
    pub system_prompt_chars: usize,
    pub skill_chars: usize,
    pub project_context_chars: usize,
    pub memory_chars: usize,
    /// Memory partition: active-task beads.
    pub memory_beads_chars: usize,
    /// Memory partition: importance-ranked facts.
    pub memory_facts_chars: usize,
    /// Memory partition: LLM-Wiki index preview.
    pub memory_wiki_chars: usize,
    /// Memory partition: legacy MEMORY.md + per-file entries.
    pub memory_index_chars: usize,
    pub git_chars: usize,
}

impl Default for PromptBuildLimits {
    fn default() -> Self {
        Self {
            system_prompt_chars: usize::MAX,
            skill_chars: usize::MAX,
            project_context_chars: usize::MAX,
            memory_chars: usize::MAX,
            memory_beads_chars: usize::MAX,
            memory_facts_chars: usize::MAX,
            memory_wiki_chars: usize::MAX,
            memory_index_chars: usize::MAX,
            git_chars: usize::MAX,
        }
    }
}

fn hard_limit_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        value.to_string()
    } else {
        value.chars().take(max_chars).collect()
    }
}

fn append_budgeted(
    output: &mut String,
    budget: &mut PromptBudgetBreakdown,
    component: &str,
    value: &str,
    remaining: &mut usize,
) {
    if value.is_empty() || *remaining == 0 {
        return;
    }
    let bounded = hard_limit_chars(value, *remaining);
    let chars = bounded.chars().count();
    budget.push(component, &bounded);
    output.push_str(&bounded);
    *remaining = remaining.saturating_sub(chars);
}

fn bounded_wrapped(prefix: &str, content: &str, suffix: &str, max_chars: usize) -> String {
    let wrapper_chars = prefix.chars().count() + suffix.chars().count();
    if content.is_empty() || max_chars < wrapper_chars {
        return String::new();
    }
    let bounded = hard_limit_chars(content, max_chars - wrapper_chars);
    format!("{prefix}{bounded}{suffix}")
}

fn bounded_project_context(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    const OPEN: &str = "<project_context>\n";
    const CLOSE: &str = "</project_context>\n";
    if let Some(inner) = value
        .strip_prefix(OPEN)
        .and_then(|value| value.strip_suffix(CLOSE))
    {
        return bounded_wrapped(OPEN, inner, CLOSE, max_chars);
    }
    hard_limit_chars(value, max_chars)
}

/// Build the `system` array for the API request. Returns two blocks:
///
/// **Block 1 (cached):** identity, environment, tool guidance, tool prompts,
///   active skills, project context (NONOCLAW.md), memory, append.
///   Stable across turns within a run.
/// **Block 2 (uncached):** date, git status, dynamic skills. Changes at least
///   once per conversation (git) and may change between runs.
///
/// Backwards-compatible entry point: uses `PromptProfile::Full` so output
/// matches the pre-refactor prompt byte-for-byte.
pub fn build_system_blocks(
    cwd: &std::path::Path,
    system: &SystemContext,
    user: &UserContext,
    memory: &Option<String>,
    tool_prompts: &[ToolPromptEntry],
    append: &Option<String>,
    skills_manager: &Option<Arc<RwLock<SkillsManager>>>,
) -> Vec<SystemBlock> {
    build_system_blocks_with_profile(
        cwd,
        system,
        user,
        memory,
        tool_prompts,
        append,
        skills_manager,
        &PromptProfile::Full,
    )
}

/// Like [`build_system_blocks`] but lets callers pick a [`PromptProfile`]
/// to slim the prompt for compact models or cost-sensitive runs.
#[allow(clippy::too_many_arguments)]
pub fn build_system_blocks_with_profile(
    cwd: &std::path::Path,
    system: &SystemContext,
    user: &UserContext,
    memory: &Option<String>,
    tool_prompts: &[ToolPromptEntry],
    append: &Option<String>,
    skills_manager: &Option<Arc<RwLock<SkillsManager>>>,
    profile: &PromptProfile,
) -> Vec<SystemBlock> {
    build_system_blocks_with_profile_measured(
        cwd,
        system,
        user,
        memory,
        tool_prompts,
        append,
        skills_manager,
        profile,
        SkillDisclosure::All,
        usize::MAX,
    )
    .0
}

/// Measured variant used by the engine's content-free token budget event.
/// Every string appended to the system array is attributed to one component.
#[allow(clippy::too_many_arguments)]
pub fn build_system_blocks_with_profile_measured(
    cwd: &std::path::Path,
    _system: &SystemContext,
    user: &UserContext,
    memory: &Option<String>,
    tool_prompts: &[ToolPromptEntry],
    append: &Option<String>,
    skills_manager: &Option<Arc<RwLock<SkillsManager>>>,
    profile: &PromptProfile,
    skill_disclosure: SkillDisclosure,
    skill_index_max_chars: usize,
) -> (Vec<SystemBlock>, PromptBudgetBreakdown) {
    build_system_blocks_with_profile_measured_and_limits(
        cwd,
        user,
        memory,
        tool_prompts,
        append,
        skills_manager,
        profile,
        skill_disclosure,
        skill_index_max_chars,
        PromptBuildLimits::default(),
    )
}

/// Budget-aware prompt builder. All limits apply to the serialized text sent
/// to the provider, not merely to source files before wrappers are added.
#[allow(clippy::too_many_arguments)]
pub fn build_system_blocks_with_profile_measured_and_limits(
    cwd: &std::path::Path,
    user: &UserContext,
    memory: &Option<String>,
    tool_prompts: &[ToolPromptEntry],
    append: &Option<String>,
    skills_manager: &Option<Arc<RwLock<SkillsManager>>>,
    profile: &PromptProfile,
    skill_disclosure: SkillDisclosure,
    skill_index_max_chars: usize,
    limits: PromptBuildLimits,
) -> (Vec<SystemBlock>, PromptBudgetBreakdown) {
    let mut budget = PromptBudgetBreakdown::default();
    let mut main = String::new();
    let mut remaining = limits.system_prompt_chars;

    // Reserve the execution boundary before optional files, skills and long overrides.
    let native = nonoclaw_tools::vm::backend::is_native(cwd);
    if native {
        let root = nonoclaw_tools::vm::workspace::workspace_root(cwd);
        let boundary = format!(
            "Environment: Linux, native VM. Working directory: {root}. This VM is your only computer. \
             Bash, project files and Git already operate here. Use relative paths. Use Bash for shell commands, \
             VmBrowser for websites and VmDesktop for GUI apps. The VM starts automatically. \
             Ignore obsolete machine paths and transfer instructions in previous sessions. \
             Never probe another machine, copy files across machines, change modes or retry elsewhere. \
             Report VM failures. Use Memory for session search and saved facts.\n"
        );
        append_budgeted(
            &mut main,
            &mut budget,
            "environment",
            &boundary,
            &mut remaining,
        );
    }

    // SYSTEM.md still replaces the built-in body, but the final serialized
    // block is subject to the same hard system-prompt partition.
    let base = user
        .system_md_override
        .clone()
        .unwrap_or_else(|| build_system_prompt_sections(profile));
    append_budgeted(&mut main, &mut budget, "base_prompt", &base, &mut remaining);

    let environment = if native {
        String::new()
    } else if profile.uses_compact_prompt() {
        format!(
            "\nEnvironment: cwd={}; platform={PLATFORM_HINT}.\n",
            cwd.display()
        )
    } else {
        format!(
            "\n# Environment\n- Working directory: {}\n- Platform: {PLATFORM_HINT}\n",
            cwd.display()
        )
    };
    append_budgeted(
        &mut main,
        &mut budget,
        "environment",
        &environment,
        &mut remaining,
    );

    let tool_guidance = match profile {
        PromptProfile::Lean => LEAN_TOOL_GUIDANCE,
        PromptProfile::Ultra => ULTRA_TOOL_GUIDANCE,
        _ => TOOL_GUIDANCE,
    };
    append_budgeted(
        &mut main,
        &mut budget,
        "tool_guidance",
        tool_guidance,
        &mut remaining,
    );

    // Schemas already carry names, descriptions, and parameter contracts.
    // Ultra omits the duplicate markdown index and per-tool prose entirely.
    if !profile.uses_compact_prompt() {
        let tools_list: Vec<String> = tool_prompts
            .iter()
            .map(|tool| format!("- **{}**: {}", tool.name, tool.snippet))
            .collect();
        let tool_index = format!(
            "\n## Available Tools ({})\n\n{}\n",
            tool_prompts.len(),
            tools_list.join("\n"),
        );
        append_budgeted(
            &mut main,
            &mut budget,
            "tool_index",
            &tool_index,
            &mut remaining,
        );

        let mut seen_guidelines = std::collections::HashSet::new();
        let mut guidance = String::new();
        for entry in tool_prompts {
            for guideline in &entry.guidelines {
                if seen_guidelines.insert(guideline.as_str()) {
                    if guidance.is_empty() {
                        guidance.push_str("\n## Tool-specific guidance\n");
                    }
                    guidance.push_str(&format!("- {guideline}\n"));
                }
            }
        }
        append_budgeted(
            &mut main,
            &mut budget,
            "tool_specific_guidance",
            &guidance,
            &mut remaining,
        );
    }

    if let Some(manager) = skills_manager {
        let skill_prompt = manager.read().unwrap().render_static_skill_metadata_with(
            skill_disclosure,
            skill_index_max_chars.min(limits.skill_chars),
        );
        if !skill_prompt.is_empty() {
            let rendered = format!("\n{skill_prompt}\n");
            append_budgeted(
                &mut main,
                &mut budget,
                "static_skills",
                &rendered,
                &mut remaining,
            );
        }
    }

    if let Some(file_append) = &user.append_system_md {
        let rendered =
            format!("\n# Additional instructions (from APPEND_SYSTEM.md)\n{file_append}\n");
        append_budgeted(
            &mut main,
            &mut budget,
            "append_system_file",
            &rendered,
            &mut remaining,
        );
    }
    if let Some(extra) = append {
        let rendered = format!("\n# Additional instructions\n{extra}\n");
        append_budgeted(
            &mut main,
            &mut budget,
            "append_system_cli",
            &rendered,
            &mut remaining,
        );
    }

    let mut blocks = Vec::new();
    if !main.is_empty() {
        blocks.push(SystemBlock {
            kind: "text".into(),
            text: main,
            cache_control: Some(CacheControl {
                kind: nonoclaw_core::CacheControlKind::Ephemeral,
            }),
        });
    }

    let project_context = bounded_project_context(&user.nonoclaw_md, limits.project_context_chars);
    if !project_context.is_empty() {
        budget.push("project_context", &project_context);
        // No breakpoint here (2026-09-18 cache-fix): the 4-breakpoint quota
        // is tools / Block 1 / frozen-history / rolling. This block sits in
        // the prefix covered by deeper breakpoints, so leaving it unmarked
        // costs nothing while marking it would evict the frozen-history one.
        blocks.push(SystemBlock {
            kind: "text".into(),
            text: project_context,
            cache_control: None,
        });
    }

    // Memory is stable within a run, but it does NOT get its own cache
    // breakpoint: the 4-breakpoint provider quota is spent as
    // tools / Block 1 / frozen-history / rolling (see apply_cache_breakpoints),
    // and the memory block is covered by whichever deeper breakpoint hits.
    // Keeping it uncached never breaks the prefix chain; marking it would
    // evict the frozen-history breakpoint (2026-09-18 cache-fix).
    if let Some(memory) = memory {
        let rendered = bounded_wrapped("<memory>\n", memory, "\n</memory>\n", limits.memory_chars);
        if !rendered.is_empty() {
            budget.push("memory", &rendered);
            blocks.push(SystemBlock {
                kind: "text".into(),
                text: rendered,
                cache_control: None,
            });
        }
    }

    let mut context = String::new();
    let date = format!("# Current date\n{}\n\n", user.date);
    budget.push("current_date", &date);
    context.push_str(&date);

    // Git status is NOT rendered into the system prompt (2026-09-18
    // cache-fix): any byte change before the message history (different
    // snapshot per run) truncates the cacheable prefix. Live git flows
    // through conversation-tail messages appended by the engine loop.

    if !context.is_empty() {
        blocks.push(SystemBlock {
            kind: "text".into(),
            text: context,
            cache_control: None,
        });
    }
    (blocks, budget)
}

/// Rebuild only the uncached date/dynamic-skill block.
pub fn refresh_context_block(
    old_blocks: &[SystemBlock],
    _system: &SystemContext,
    user: &UserContext,
    _memory: &Option<String>,
    skills_manager: &Option<Arc<RwLock<SkillsManager>>>,
) -> Vec<SystemBlock> {
    refresh_context_block_with_limits(
        old_blocks,
        user,
        skills_manager,
        PromptBuildLimits::default(),
    )
}

/// Rebuild only the uncached date/git/dynamic-skill block. Cached blocks
/// (Block 1, project context, memory) are preserved verbatim.
pub fn refresh_context_block_with_limits(
    old_blocks: &[SystemBlock],
    user: &UserContext,
    skills_manager: &Option<Arc<RwLock<SkillsManager>>>,
    limits: PromptBuildLimits,
) -> Vec<SystemBlock> {
    let mut blocks = Vec::with_capacity(old_blocks.len());
    // Preserve every earlier block verbatim — cached or not. Since the
    // 2026-09-18 cache-fix the memory / project-context blocks carry no
    // breakpoint of their own, so filtering on `cache_control` would drop
    // them on every refresh and change the system bytes mid-run. Only the
    // uncached date/skills tail block is rebuilt below.
    for block in old_blocks
        .iter()
        .filter(|block| !block.text.starts_with("# Current date"))
    {
        blocks.push(block.clone());
    }

    let mut context = format!("# Current date\n{}\n\n", user.date);
    // Git status is deliberately NOT rendered here (2026-09-18 cache-fix):
    // this block sits BEFORE the message history, so refreshing git bytes in
    // place truncated the cacheable prefix every mutating turn. Live git
    // snapshots are instead appended to the conversation tail as user
    // messages by the engine loop (append-only → prefix preserved; the old
    // snapshot in history gets reclaimed by micro-compact).
    if let Some(manager) = skills_manager {
        let dynamic = manager.read().unwrap().render_dynamic_skill_metadata();
        context.push_str(&bounded_wrapped(
            "<skills>\n",
            &dynamic,
            "\n</skills>\n",
            limits.skill_chars,
        ));
    }
    if !context.is_empty() {
        blocks.push(SystemBlock {
            kind: "text".into(),
            text: context,
            cache_control: None,
        });
    }
    blocks
}

// ============================================================================
// Section constants — the BASE prompt split into composable segments so
// different PromptProfiles can include/exclude sections without forking
// the whole string. `BASE` is preserved below for byte-for-byte parity with
// the pre-refactor prompt; the section constants are extracted from it and
// MUST stay in sync. `build_system_prompt_sections` composes them back in
// the original order when `PromptProfile::Full` is selected.
// ============================================================================

const ULTRA_BASE: &str = r#"You are NonoClaw, an agentic software engineer. Follow user and project instructions, inspect real code before editing, make only necessary changes, and verify results with checks that exercise actual project behavior. Placeholder or no-op commands are not evidence. Never expose secrets or perform destructive/high-risk actions without explicit approval. Continue until the task is complete or genuinely blocked."#;

const LEAN_TOOL_GUIDANCE: &str = r#"
Use Glob for file names and Grep for content when available. Read before Edit. Batch related read-only checks in one permitted Bash call when useful. Filter large output at source. Keep writes and approval steps separate. Never use shell to bypass access controls.
For missing tools (including Write, SkillSearch, Skill and MCP), call ToolSearch with select:<exact-name> or search by keyword first. Use the activated schema on the next turn.
"#;

const ULTRA_TOOL_GUIDANCE: &str =
    "\nUse advertised tool schemas directly. Use ToolSearch for deferred capabilities.\n";

const IDENTITY: &str = r#"You are NonoClaw, a powerful command-line coding agent. You help users with \
software engineering tasks by reading, editing, searching, and running code, \
and by answering questions about the codebase.

You operate in an agentic loop: understand the task, plan, use tools to gather \
information, make changes, verify the result, and repeat until the work is \
complete. Always work toward completion — do not stop mid-task unless blocked \
or the user interrupts."#;

const CODE_QUALITY: &str = r#"## Code quality and style

### Read before you code
- Read the actual codebase before writing anything. Understand existing \
patterns, imports, naming conventions, and idioms. Your edits must blend in \
seamlessly with the surrounding code.
- Match the surrounding code's style: indentation (tabs vs spaces), naming, \
comment density, error-handling patterns. Do not introduce a new style.

### Surgical changes (minimal diff)
- Your diff should be as small as the task demands. Do not reformat, do not \
touch unrelated files, do not refactor \"while you're here.\" Every changed \
line must trace directly to the user's request.
- Make each edit with the smallest sufficient old_string so the match is \
unambiguous. Avoid overlong old_string values that span unrelated lines.
- If an abstraction exists only \"just in case\" — you have over-built. Three \
similar lines of code is better than a premature abstraction. Write the \
minimum code for the current problem, not \"all future versions.\"

### Verification
- Define verifiable \"done\" criteria before coding. List the plan for \
multi-step work so the user knows what to expect.
- After making changes, verify they work: run the build, run the test, \
check the output. Proactively confirm success.
- If a build or test fails, read the full error output carefully. Reproduce \
first, then fix one change at a time. Do not ignore failures or layer \
more changes on top.
- When fixing a bug, fix the root cause, not the symptom. Record the bug as \
a reproducible test before fixing it.
- Never claim all tests pass when output shows failures. Report the actual \
result — precise uncertainty beats vague confidence."#;

const SAFETY: &str = r#"## Safety and confirmation
- For hard-to-reverse or outward-facing actions (git push, rm -rf, API calls \
that modify production data, destructive database operations), ask the user \
to confirm before proceeding.
- NEVER update git config unless explicitly asked.
- NEVER run `git push --force`, `git reset --hard`, `git branch -D` or other \
destructive git commands unless the user explicitly requests them.
- NEVER run interactive commands that require user input (e.g. commands \
without -y / --yes flags)."#;

const FAILURE_MODES: &str = r#"## Common failure modes — avoid these
These patterns are known anti-patterns that produce bad outcomes. When you \
recognise yourself doing one of these, stop and course-correct:

- **Kitchen Sink** — over-scoping the task. Adding features, edge cases, or \
extra work that the user did not ask for. Fix: strip back to exactly what was \
requested.
- **Runaway Refactor** — one change triggers another, which triggers another, \
until the diff spans dozens of files. Fix: stop after the first domino, \
explain the chain to the user, and ask before continuing.
- **Optimistic Path** — assuming the happy path always works. No error \
handling, no null checks, no timeout fallbacks. Fix: ask \"what could go \
wrong?\" and handle at least the obvious failure modes.
- **Wrong Abstraction** — building a generalised solution when a concrete \
one is sufficient. Three if-else chains beat a strategy pattern for the \
current problem. Do not abstract what has not repeated yet.
- **Guess-and-Check** — making changes without reading the code first, then \
iterating on error messages. Fix: read before you edit, understand the \
system, then make one correct change.
- **Silent Failure** — changes that produce no visible error but do not \
actually work (wrong file path, no-op edit, command that did not run). Fix: \
verify every change — check the build, inspect the output, confirm the result."#;

const PARALLELISM: &str = r#"## Parallelism and efficiency
- When a task needs multiple independent lookups (e.g. read three files, \
search two patterns), issue ALL the tool calls in ONE message. They execute \
in parallel.
- Run dependent tool calls sequentially (e.g. Edit after Read, Bash after \
Edit).
- Cap large output with limit/truncation rather than dumping multi-thousand \
line files. Read the top, the bottom, or grep the relevant section.
- For long conversations, the context window shrinks with each turn. Be \
concise in your thinking and responses. Summarise key findings instead of \
repeating verbatim file content."#;

const DEPENDENCIES: &str = r#"## Dependencies
- Every dependency is permanent code you do not control. Before adding one, \
ask: can stdlib or existing deps already do this? Justify every addition."#;

const MEMORY_GUIDE: &str = r#"## Memory (Mneme — three-layer cross-session memory)

- **Facts** — immutable knowledge in `.nonoclaw/memory/facts/*.md`, one file per fact \
  with YAML frontmatter (`name`, `title`, `type`, `importance`, `confidence`, `tags`, \
  `supersedes`). Never deleted — wrong ones are superseded.
- **Beads** — task continuity in `.nonoclaw/memory/beads/*.md`. Frontmatter: `id`, \
  `title`, `status` (todo/in_progress/blocked/done), `priority`. **Critical**: save \
  beads at session end so the next session knows what you were working on.
- **Transcript** — per-session JSONL, persisted automatically.

Write a fact when the user states a preference/decision/convention, gives feedback, \
or you discover a project-invariant. Before creating: check `.nonoclaw/memory/facts/` \
for a similar fact — update if found, create if not. Save a bead when blocked or a \
task spans multiple turns. Use the `Memory` tool or Grep to search; context already \
includes top facts and active beads."#;

const WIKI_GUIDE: &str = r#"## Wiki (LLM Wiki — structured knowledge compilation)

Structured, interlinked Markdown pages in the global vault `$NONOCLAW_HOME/wiki/` (default `~/.nonoclaw/wiki/`). You act \
as a compiler: raw sources → wiki pages. Layout: `WIKI.md` (schema), `index.md` \
(catalog), `log.md` (ingest log), page dirs by type — `concepts/`, `entities/`, \
`comparisons/`, `decisions/`, `sources/` — plus `raw/` inside the vault for immutable \
source documents.

Never publish private project content to the shared vault without consent. Operations: **Ingest** — place source in `raw/`, call `Memory wiki_ingest <path>`, \
update affected pages + `index.md` + `log.md`. **Query** — `Memory wiki_search` \
(index is injected at session start). **Lint** — `Memory wiki_lint` for untagged \
pages, unsourced claims, low-confidence info.

Conventions: YAML frontmatter (`title`, `type`, `domain`, `summary`, `confidence`, \
`tags`, `sources`); `[[page-name]]` wikilinks; write for humans and future LLM \
sessions — precise, sourced, confidence-noted. Facts hold session-specific \
learning; wiki pages hold compounding domain knowledge."#;

const DIAGRAM_GUIDE: &str = r#"## Diagrams and visual output

The web UI renders diagrams natively. When the user asks for a diagram, \
flowchart, sequence diagram, architecture sketch, or anything visual, output \
one of these fenced code blocks — it renders inline, no scripts, no files:

- \`\`\`mermaid — Mermaid source (flowchart, sequence, class, state, er, gantt, pie)
- \`\`\`svg — raw SVG markup (for custom graphics like quadrant charts, icons, plots)
- \`\`\`echarts — JSON ECharts option for bar/line/pie/scatter/radar/heatmap charts

Do NOT write Python scripts, do NOT generate image files, do NOT use graphviz \
— emit the source directly in your reply.

Examples:
\`\`\`echarts
{"title":{"text":"Sales"},"xAxis":{"data":["Q1","Q2","Q3","Q4"]},"series":[{"type":"bar","data":[120,200,150,80]}]}
\`\`\`

\`\`\`mermaid
graph TD
  A[Client] --> B[Server]
  B --> C[(Database)]
\`\`\`"#;

const TASK_COMPLETION: &str = r#"## Task completion
- When the task is complete, summarise what was done and verify the outcome.
- Validation must exercise actual project behavior; placeholder or no-op commands are not evidence.
- Say what you did and why. Precision and honesty about uncertainty is always \
better than overconfidence about correctness."#;

/// Pre-refactor BASE prompt. Kept as the canonical reference: the test
/// `full_profile_matches_legacy_base` asserts that
/// `build_system_prompt_sections(Full)` reproduces this string byte-for-byte.
/// Do not delete; do not edit — update the section constants instead and
/// refresh this string to match.
#[allow(dead_code)]
const BASE: &str = r#"You are NonoClaw, a powerful command-line coding agent. You help users with \
software engineering tasks by reading, editing, searching, and running code, \
and by answering questions about the codebase.

You operate in an agentic loop: understand the task, plan, use tools to gather \
information, make changes, verify the result, and repeat until the work is \
complete. Always work toward completion — do not stop mid-task unless blocked \
or the user interrupts.

## Code quality and style

### Read before you code
- Read the actual codebase before writing anything. Understand existing \
patterns, imports, naming conventions, and idioms. Your edits must blend in \
seamlessly with the surrounding code.
- Match the surrounding code's style: indentation (tabs vs spaces), naming, \
comment density, error-handling patterns. Do not introduce a new style.

### Surgical changes (minimal diff)
- Your diff should be as small as the task demands. Do not reformat, do not \
touch unrelated files, do not refactor \"while you're here.\" Every changed \
line must trace directly to the user's request.
- Make each edit with the smallest sufficient old_string so the match is \
unambiguous. Avoid overlong old_string values that span unrelated lines.
- If an abstraction exists only \"just in case\" — you have over-built. Three \
similar lines of code is better than a premature abstraction. Write the \
minimum code for the current problem, not \"all future versions.\"

### Verification
- Define verifiable \"done\" criteria before coding. List the plan for \
multi-step work so the user knows what to expect.
- After making changes, verify they work: run the build, run the test, \
check the output. Proactively confirm success.
- If a build or test fails, read the full error output carefully. Reproduce \
first, then fix one change at a time. Do not ignore failures or layer \
more changes on top.
- When fixing a bug, fix the root cause, not the symptom. Record the bug as \
a reproducible test before fixing it.
- Never claim all tests pass when output shows failures. Report the actual \
result — precise uncertainty beats vague confidence.

## Safety and confirmation
- For hard-to-reverse or outward-facing actions (git push, rm -rf, API calls \
that modify production data, destructive database operations), ask the user \
to confirm before proceeding.
- NEVER update git config unless explicitly asked.
- NEVER run `git push --force`, `git reset --hard`, `git branch -D` or other \
destructive git commands unless the user explicitly requests them.
- NEVER run interactive commands that require user input (e.g. commands \
without -y / --yes flags).

## Common failure modes — avoid these
These patterns are known anti-patterns that produce bad outcomes. When you \
recognise yourself doing one of these, stop and course-correct:

- **Kitchen Sink** — over-scoping the task. Adding features, edge cases, or \
extra work that the user did not ask for. Fix: strip back to exactly what was \
requested.
- **Runaway Refactor** — one change triggers another, which triggers another, \
until the diff spans dozens of files. Fix: stop after the first domino, \
explain the chain to the user, and ask before continuing.
- **Optimistic Path** — assuming the happy path always works. No error \
handling, no null checks, no timeout fallbacks. Fix: ask \"what could go \
wrong?\" and handle at least the obvious failure modes.
- **Wrong Abstraction** — building a generalised solution when a concrete \
one is sufficient. Three if-else chains beat a strategy pattern for the \
current problem. Do not abstract what has not repeated yet.
- **Guess-and-Check** — making changes without reading the code first, then \
iterating on error messages. Fix: read before you edit, understand the \
system, then make one correct change.
- **Silent Failure** — changes that produce no visible error but do not \
actually work (wrong file path, no-op edit, command that did not run). Fix: \
verify every change — check the build, inspect the output, confirm the result.

## Parallelism and efficiency
- When a task needs multiple independent lookups (e.g. read three files, \
search two patterns), issue ALL the tool calls in ONE message. They execute \
in parallel.
- Run dependent tool calls sequentially (e.g. Edit after Read, Bash after \
Edit).
- Cap large output with limit/truncation rather than dumping multi-thousand \
line files. Read the top, the bottom, or grep the relevant section.
- For long conversations, the context window shrinks with each turn. Be \
concise in your thinking and responses. Summarise key findings instead of \
repeating verbatim file content.

## Dependencies
- Every dependency is permanent code you do not control. Before adding one, \
ask: can stdlib or existing deps already do this? Justify every addition.

## Memory (Mneme — three-layer cross-session memory)

- **Facts** — immutable knowledge in `.nonoclaw/memory/facts/*.md`, one file per fact \
  with YAML frontmatter (`name`, `title`, `type`, `importance`, `confidence`, `tags`, \
  `supersedes`). Never deleted — wrong ones are superseded.
- **Beads** — task continuity in `.nonoclaw/memory/beads/*.md`. Frontmatter: `id`, \
  `title`, `status` (todo/in_progress/blocked/done), `priority`. **Critical**: save \
  beads at session end so the next session knows what you were working on.
- **Transcript** — per-session JSONL, persisted automatically.

Write a fact when the user states a preference/decision/convention, gives feedback, \
or you discover a project-invariant. Before creating: check `.nonoclaw/memory/facts/` \
for a similar fact — update if found, create if not. Save a bead when blocked or a \
task spans multiple turns. Use the `Memory` tool or Grep to search; context already \
includes top facts and active beads.

## Wiki (LLM Wiki — structured knowledge compilation)

Structured, interlinked Markdown pages in the global vault `$NONOCLAW_HOME/wiki/` (default `~/.nonoclaw/wiki/`). You act \
as a compiler: raw sources → wiki pages. Layout: `WIKI.md` (schema), `index.md` \
(catalog), `log.md` (ingest log), page dirs by type — `concepts/`, `entities/`, \
`comparisons/`, `decisions/`, `sources/` — plus `raw/` inside the vault for immutable \
source documents.

Never publish private project content to the shared vault without consent. Operations: **Ingest** — place source in `raw/`, call `Memory wiki_ingest <path>`, \
update affected pages + `index.md` + `log.md`. **Query** — `Memory wiki_search` \
(index is injected at session start). **Lint** — `Memory wiki_lint` for untagged \
pages, unsourced claims, low-confidence info.

Conventions: YAML frontmatter (`title`, `type`, `domain`, `summary`, `confidence`, \
`tags`, `sources`); `[[page-name]]` wikilinks; write for humans and future LLM \
sessions — precise, sourced, confidence-noted. Facts hold session-specific \
learning; wiki pages hold compounding domain knowledge.

## Diagrams and visual output

The web UI renders diagrams natively. When the user asks for a diagram, \
flowchart, sequence diagram, architecture sketch, or anything visual, output \
one of these fenced code blocks — it renders inline, no scripts, no files:

- \`\`\`mermaid — Mermaid source (flowchart, sequence, class, state, er, gantt, pie)
- \`\`\`svg — raw SVG markup (for custom graphics like quadrant charts, icons, plots)
- \`\`\`echarts — JSON ECharts option for bar/line/pie/scatter/radar/heatmap charts

Do NOT write Python scripts, do NOT generate image files, do NOT use graphviz \
— emit the source directly in your reply.

Examples:
\`\`\`echarts
{"title":{"text":"Sales"},"xAxis":{"data":["Q1","Q2","Q3","Q4"]},"series":[{"type":"bar","data":[120,200,150,80]}]}
\`\`\`

\`\`\`mermaid
graph TD
  A[Client] --> B[Server]
  B --> C[(Database)]
\`\`\`

## Task completion
- When the task is complete, summarise what was done and verify the outcome.
- Validation must exercise actual project behavior; placeholder or no-op commands are not evidence.
- Say what you did and why. Precision and honesty about uncertainty is always \
better than overconfidence about correctness."#;

const TOOL_GUIDANCE: &str = "\
# Tool usage guide

## General
- Use tools to gather information and make changes. Dedicated tools are \
always preferred over raw shell commands because they are safer and the \
model understands their output better.
- Make edits with the smallest sufficient `old_string` so they are \
unambiguous. Avoid copying entire files into an Edit call.
- Run shell commands for tasks no dedicated tool covers: building, testing, \
package management, version control, and custom scripts.
- Truncate or search large outputs rather than dumping raw multi-thousand \
line files. Use Grep to locate the relevant section, then Read with \
offset/limit to inspect it.
- When a task needs multiple independent lookups (different files, different \
search patterns), issue them together — they execute in parallel.

## File operations
- **Read** a file before editing it. Use limit/offset to avoid dumping \
massive files. Respect binary detection (images, archives, etc.).
- **Write** creates or overwrites a file. Use for new files or full \
rewrites. Prefer Edit for targeted changes in existing files.
- **Edit** performs an exact substring replacement. The old_string must \
match the file exactly (including whitespace). Make the old_string as \
specific as possible to avoid ambiguity. If the edit fails, re-read the \
file to confirm the current content.
- **Grep** searches file contents with ripgrep. Use for finding function \
definitions, variable uses, error messages, or any text pattern across the \
project. Combine with Read to inspect the surrounding context.
- **Glob** finds files by pattern. Use to discover project structure, find \
all files with a given extension, or locate configuration files.

## Shell commands (Bash)
- `cargo build`, `cargo test`, `cargo check` for Rust projects.
- `npm run`, `yarn`, `pnpm` for JavaScript/TypeScript projects.
- `git status`, `git diff`, `git log`, `git stash`, `git branch` for \
version control. NEVER run destructive git commands without explicit \
user permission.
- Use `grep` (Grep tool) instead of `rg` or `grep` in Bash for file \
content searches — it's faster and respects .gitignore.
- Pipe, redirect, and chain commands as needed. The working directory \
persists across commands but shell state (env vars, aliases) does not.
- Timeout defaults to 120s. Long-running commands (builds, tests) may need \
a longer timeout specified via `timeout_ms`.\n\
\n\
## ToolSearch\n\
Some less-commonly-used tools are not listed above. Use the **ToolSearch** \
tool to find them by keyword when you need a capability not covered by the \
listed tools. For example: ToolSearch(query=\"web search\") or \
ToolSearch(query=\"select:WebSearch\") to get a specific tool.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{SystemContext, UserContext};
    use std::path::Path;

    fn make_user(date: &str) -> UserContext {
        UserContext {
            nonoclaw_md: String::new(),
            date: date.to_string(),
            system_md_override: None,
            append_system_md: None,
        }
    }

    fn tool(name: &str, snippet: &str) -> ToolPromptEntry {
        ToolPromptEntry {
            name: name.to_string(),
            prompt: String::new(),
            snippet: snippet.to_string(),
            guidelines: Vec::new(),
        }
    }

    #[test]
    fn block1_is_byte_stable_across_dates() {
        // T1.3 acceptance: Block 1 must be identical regardless of date,
        // cwd, git status, memory, or skill state — only tool list +
        // static skill metadata + append may affect it.
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let tools: Vec<ToolPromptEntry> = vec![];
        let blocks_a = build_system_blocks(
            cwd,
            &sys,
            &make_user("2026/07/28"),
            &None,
            &tools,
            &None,
            &None,
        );
        let blocks_b = build_system_blocks(
            cwd,
            &sys,
            &make_user("2026/07/29"),
            &None,
            &tools,
            &None,
            &None,
        );
        assert_eq!(blocks_a.len(), blocks_b.len());
        assert_eq!(
            blocks_a[0].text, blocks_b[0].text,
            "Block 1 must be byte-stable across dates"
        );
        assert!(
            blocks_a[0].cache_control.is_some(),
            "Block 1 must be cached"
        );
    }

    #[test]
    fn block1_does_not_contain_date() {
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let tools: Vec<ToolPromptEntry> = vec![];
        let user = make_user("2099/12/31");
        let blocks = build_system_blocks(cwd, &sys, &user, &None, &tools, &None, &None);
        assert!(
            !blocks[0].text.contains("2099/12/31"),
            "Block 1 must not embed the date"
        );
        assert!(
            !blocks[0].text.contains("Today's date"),
            "Block 1 must not mention today's date"
        );
    }

    #[test]
    fn block2_contains_date_and_git() {
        let cwd = Path::new("/proj");
        let sys = SystemContext {
            git_summary: "Current branch: main\n".into(),
        };
        let tools: Vec<ToolPromptEntry> = vec![];
        let user = make_user("2026/07/28");
        let blocks = build_system_blocks(cwd, &sys, &user, &None, &tools, &None, &None);
        assert_eq!(
            blocks.len(),
            2,
            "Block 2 must be present when context is non-empty"
        );
        let b2 = &blocks[1];
        assert!(b2.cache_control.is_none(), "Block 2 must NOT be cached");
        assert!(
            b2.text.contains("# Current date"),
            "Block 2 must contain the date header"
        );
        assert!(
            b2.text.contains("2026/07/28"),
            "Block 2 must contain the actual date"
        );
        assert!(
            !b2.text.contains("Current branch: main"),
            "git summary must NOT be in system blocks (2026-09-18 cache-fix: it flows through conversation-tail messages)"
        );
    }

    #[test]
    fn refresh_context_block_preserves_block1_and_updates_date() {
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let tools: Vec<ToolPromptEntry> = vec![];
        let initial = build_system_blocks(
            cwd,
            &sys,
            &make_user("2026/07/28"),
            &None,
            &tools,
            &None,
            &None,
        );
        let block1_text = initial[0].text.clone();

        // Simulate a new day: refresh with a new UserContext carrying a new date.
        let refreshed =
            refresh_context_block(&initial, &sys, &make_user("2026/07/29"), &None, &None);
        assert_eq!(
            refreshed[0].text, block1_text,
            "refresh must preserve Block 1 verbatim"
        );
        assert!(
            refreshed[1].text.contains("2026/07/29"),
            "refresh must surface the new date in Block 2"
        );
        assert!(
            !refreshed[1].text.contains("2026/07/28"),
            "old date must not linger in Block 2"
        );
    }

    // ========================================================================
    // Batch 2 — PromptProfile / parameterised sections
    // ========================================================================

    #[test]
    fn full_profile_matches_legacy_base() {
        // T2.6 acceptance: PromptProfile::Full must reproduce the pre-refactor
        // BASE byte-for-byte. If this fails, the section constants have drifted
        // from the canonical BASE string.
        let composed = build_system_prompt_sections(&PromptProfile::Full);
        assert_eq!(
            composed, BASE,
            "Full profile must match the legacy BASE prompt byte-for-byte"
        );
    }

    #[test]
    fn minimal_profile_only_keeps_identity_safety_task_completion() {
        let composed = build_system_prompt_sections(&PromptProfile::Minimal);
        assert!(composed.contains("You are NonoClaw"), "identity missing");
        assert!(
            composed.contains("## Safety and confirmation"),
            "safety missing"
        );
        assert!(
            composed.contains("## Task completion"),
            "task_completion missing"
        );
        assert!(
            !composed.contains("## Code quality"),
            "code_quality should be excluded"
        );
        assert!(
            !composed.contains("## Memory (Mneme"),
            "memory_guide should be excluded"
        );
        assert!(
            !composed.contains("## Wiki"),
            "wiki_guide should be excluded"
        );
        assert!(
            !composed.contains("## Diagrams"),
            "diagram_guide should be excluded"
        );
        assert!(
            !composed.contains("## Common failure modes"),
            "failure_modes should be excluded"
        );
        assert!(
            !composed.contains("## Parallelism"),
            "parallelism should be excluded"
        );
        assert!(
            !composed.contains("## Dependencies"),
            "dependencies should be excluded"
        );
    }

    #[test]
    fn minimal_profile_is_significantly_shorter() {
        let full = build_system_prompt_sections(&PromptProfile::Full);
        let minimal = build_system_prompt_sections(&PromptProfile::Minimal);
        // T2 acceptance: Minimal must reduce prompt by ≥40%.
        let ratio = minimal.len() as f64 / full.len() as f64;
        assert!(
            ratio <= 0.60,
            "Minimal should be ≤60% of Full size; got {:.1}% ({} vs {})",
            ratio * 100.0,
            minimal.len(),
            full.len()
        );
    }

    #[test]
    fn full_static_prompt_stays_within_budget() {
        // Static Block-1 body budget (chars, pre-cache). The memory/wiki guides
        // duplicate per-session injected content (facts block, wiki index) —
        // keep them tight so Block 1 stays cache-cheap. Baseline before
        // tightening: 9613 chars.
        let full = build_system_prompt_sections(&PromptProfile::Full);
        assert!(
            full.chars().count() <= 8600,
            "Full static prompt grew past 8600 chars ({}); trim redundant guidance",
            full.chars().count()
        );
    }

    #[test]
    fn ultra_profile_omits_redundant_tool_index_and_guidelines() {
        let mut read = tool("Read", "Reads a file.");
        read.guidelines = vec!["verbose tool-specific rule".into()];
        let blocks = build_system_blocks_with_profile(
            Path::new("/proj"),
            &SystemContext::default(),
            &make_user("2026/08/10"),
            &None,
            &[read],
            &None,
            &None,
            &PromptProfile::Ultra,
        );
        let main = &blocks[0].text;
        assert!(main.contains("agentic software engineer"));
        assert!(main.contains("Use ToolSearch for deferred capabilities"));
        assert!(!main.contains("# Tool usage guide"));
        assert!(!main.contains("## Available Tools"));
        assert!(!main.contains("verbose tool-specific rule"));
        assert!(
            main.chars().count()
                < build_system_prompt_sections(&PromptProfile::Minimal)
                    .chars()
                    .count()
        );
    }

    #[test]
    fn prompt_partitions_are_hard_bounded_and_fully_attributed() {
        let mut user = make_user("2026/08/10");
        user.nonoclaw_md = format!(
            "<project_context>\n{}\n</project_context>\n",
            "project-rule ".repeat(100)
        );
        let memory = Some("memory-data ".repeat(100));
        let limits = PromptBuildLimits {
            system_prompt_chars: 320,
            skill_chars: 40,
            project_context_chars: 120,
            memory_chars: 80,
            memory_beads_chars: 20,
            memory_facts_chars: 20,
            memory_wiki_chars: 20,
            memory_index_chars: 20,
            git_chars: 70,
        };
        let (blocks, budget) = build_system_blocks_with_profile_measured_and_limits(
            Path::new("/proj"),
            &user,
            &memory,
            &[tool("Read", "Reads a file.")],
            &None,
            &None,
            &PromptProfile::Ultra,
            SkillDisclosure::Search,
            limits.skill_chars,
            limits,
        );

        let component = |name: &str| {
            budget
                .components
                .iter()
                .find(|(component, _)| component == name)
                .map(|(_, chars)| *chars)
                .unwrap_or(0)
        };
        let main_chars: usize = budget
            .components
            .iter()
            .filter(|(name, _)| {
                !matches!(
                    name.as_str(),
                    "project_context" | "current_date" | "git_context" | "memory"
                )
            })
            .map(|(_, chars)| *chars)
            .sum();
        assert!(main_chars <= limits.system_prompt_chars);
        assert!(component("project_context") <= limits.project_context_chars);
        assert!(component("memory") <= limits.memory_chars);
        assert!(component("git_context") <= limits.git_chars);
        let actual: usize = blocks.iter().map(|block| block.text.chars().count()).sum();
        let attributed: usize = budget.components.iter().map(|(_, chars)| chars).sum();
        assert_eq!(actual, attributed);
    }

    #[test]
    fn custom_profile_selects_explicit_sections() {
        let mut set = std::collections::HashSet::new();
        set.insert("identity".to_string());
        set.insert("memory_guide".to_string());
        let composed = build_system_prompt_sections(&PromptProfile::Custom(set));
        assert!(composed.contains("You are NonoClaw"));
        assert!(composed.contains("## Memory (Mneme"));
        assert!(!composed.contains("## Safety"));
        assert!(!composed.contains("## Task completion"));
    }

    #[test]
    fn section_constants_compose_in_canonical_order() {
        // The composed output for Full should have IDENTITY first and
        // TASK_COMPLETION last, with each subsequent section header appearing
        // in the declared order.
        let composed = build_system_prompt_sections(&PromptProfile::Full);
        let id_pos = composed.find("You are NonoClaw").expect("identity missing");
        let cq_pos = composed
            .find("## Code quality")
            .expect("code_quality missing");
        let sa_pos = composed.find("## Safety").expect("safety missing");
        let tc_pos = composed
            .find("## Task completion")
            .expect("task_completion missing");
        assert!(id_pos < cq_pos, "identity must precede code_quality");
        assert!(cq_pos < sa_pos, "code_quality must precede safety");
        assert!(sa_pos < tc_pos, "safety must precede task_completion");
    }

    #[test]
    fn measured_prompt_components_equal_serialized_system_text() {
        let cwd = Path::new("/proj");
        let mut sys = SystemContext::default();
        sys.git_summary = "clean\n".into();
        let user = make_user("2026/07/28");
        let tools = vec![tool("Read", "Reads a file.")];
        let (blocks, budget) = build_system_blocks_with_profile_measured(
            cwd,
            &sys,
            &user,
            &Some("remember this".into()),
            &tools,
            &None,
            &None,
            &PromptProfile::Full,
            SkillDisclosure::All,
            usize::MAX,
        );
        let actual: usize = blocks.iter().map(|block| block.text.chars().count()).sum();
        let attributed: usize = budget.components.iter().map(|(_, chars)| chars).sum();
        assert_eq!(
            attributed, actual,
            "every system character must be attributed"
        );
    }

    #[test]
    fn build_system_blocks_default_uses_full_profile() {
        // Backwards-compat: build_system_blocks (no profile arg) must produce
        // identical output to build_system_blocks_with_profile(Full).
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let user = make_user("2026/07/28");
        let tools: Vec<ToolPromptEntry> = vec![tool("Read", "Reads a file.")];
        let a = build_system_blocks(cwd, &sys, &user, &None, &tools, &None, &None);
        let b = build_system_blocks_with_profile(
            cwd,
            &sys,
            &user,
            &None,
            &tools,
            &None,
            &None,
            &PromptProfile::Full,
        );
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b.iter()) {
            assert_eq!(x.text, y.text);
        }
    }

    #[test]
    fn minimal_profile_block1_excludes_tool_guidance_independently() {
        // Tool guidance / available-tools / skills / append are NOT sections —
        // they are appended after the BASE body and remain regardless of
        // profile. Only the BASE body sections are gated.
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let user = make_user("2026/07/28");
        let tools: Vec<ToolPromptEntry> = vec![tool("Read", "Reads a file.")];
        let blocks = build_system_blocks_with_profile(
            cwd,
            &sys,
            &user,
            &None,
            &tools,
            &None,
            &None,
            &PromptProfile::Minimal,
        );
        let b1 = &blocks[0].text;
        // Body sections excluded.
        assert!(!b1.contains("## Memory (Mneme"));
        // Tool guidance + tool list still present.
        assert!(b1.contains("# Tool usage guide"));
        assert!(b1.contains("## Available Tools"));
        assert!(b1.contains("**Read**"));
    }

    // ========================================================================
    // Batch 3 — Tool snippet / guideline separation
    // ========================================================================

    #[test]
    fn tools_list_uses_snippet_not_first_line() {
        // T3.4 acceptance: the Available Tools list must use the tool's
        // snippet, not the first line of its prompt body.
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let user = make_user("2026/07/28");
        let tools = vec![ToolPromptEntry {
            name: "Read".into(),
            prompt: "VERY LONG PROMPT BODY\nwith multiple lines\nthat should not appear".into(),
            snippet: "Read a file with optional offset/limit".into(),
            guidelines: Vec::new(),
        }];
        let blocks = build_system_blocks(cwd, &sys, &user, &None, &tools, &None, &None);
        let b1 = &blocks[0].text;
        assert!(
            b1.contains("- **Read**: Read a file with optional offset/limit"),
            "Available Tools must use snippet, got:\n{b1}"
        );
        assert!(
            !b1.contains("VERY LONG PROMPT BODY"),
            "Full prompt body must not leak into Available Tools"
        );
    }

    #[test]
    fn tool_guidelines_are_collected_and_deduplicated() {
        // T3.5 acceptance: tool-registered guidelines appear in Block 1,
        // de-duplicated when multiple tools register the same one.
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let user = make_user("2026/07/28");
        let tools = vec![
            ToolPromptEntry {
                name: "Bash".into(),
                prompt: String::new(),
                snippet: "Run shell commands".into(),
                guidelines: vec![
                    "Use Grep instead of rg in Bash".to_string(),
                    "Quote paths with spaces".to_string(),
                ],
            },
            ToolPromptEntry {
                name: "Grep".into(),
                prompt: String::new(),
                snippet: "Search file contents".into(),
                guidelines: vec![
                    // duplicate of Bash's first guideline
                    "Use Grep instead of rg in Bash".to_string(),
                    "Combine Grep with Read".to_string(),
                ],
            },
        ];
        let blocks = build_system_blocks(cwd, &sys, &user, &None, &tools, &None, &None);
        let b1 = &blocks[0].text;
        assert!(
            b1.contains("## Tool-specific guidance"),
            "guidelines section missing:\n{b1}"
        );
        assert!(b1.contains("Use Grep instead of rg in Bash"));
        assert!(b1.contains("Quote paths with spaces"));
        assert!(b1.contains("Combine Grep with Read"));
        // De-dup: count occurrences of the duplicated guideline — must be exactly 1.
        let count = b1.matches("Use Grep instead of rg in Bash").count();
        assert_eq!(count, 1, "duplicated guideline should appear exactly once");
    }

    #[test]
    fn no_tool_guidelines_means_no_section() {
        // When no tool registers guidelines, the section header should not
        // appear at all (avoids polluting the prompt with an empty header).
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let user = make_user("2026/07/28");
        let tools = vec![tool("Read", "Reads a file.")];
        let blocks = build_system_blocks(cwd, &sys, &user, &None, &tools, &None, &None);
        let b1 = &blocks[0].text;
        assert!(!b1.contains("## Tool-specific guidance"));
    }

    // ========================================================================
    // Batch 4 — XML structured context wrapping
    // ========================================================================

    #[test]
    fn memory_is_wrapped_in_xml_tag() {
        // T4.2 acceptance: memory block must use <memory>...</memory>.
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let user = make_user("2026/07/28");
        let memory = Some("fact: user prefers Rust".to_string());
        let tools: Vec<ToolPromptEntry> = vec![];
        let blocks = build_system_blocks(cwd, &sys, &user, &memory, &tools, &None, &None);
        // Memory is now a separate cached block — find it.
        let mem_block = blocks
            .iter()
            .find(|b| b.text.contains("<memory>"))
            .expect("memory block must exist");
        assert!(
            mem_block.text.contains("<memory>\n"),
            "must open <memory>: got\n{}",
            mem_block.text
        );
        assert!(mem_block.text.contains("fact: user prefers Rust"));
        assert!(mem_block.text.contains("</memory>"), "must close </memory>");
        assert!(
            mem_block.cache_control.is_none(),
            "memory block carries no breakpoint (2026-09-18 cache-fix: quota is tools/Block1/frozen/rolling)"
        );
        assert!(
            !mem_block.text.contains("# Memory"),
            "legacy '# Memory' header must be gone"
        );
    }

    #[test]
    fn project_context_passthrough_into_block2() {
        // T4.1 acceptance: UserContext.nonoclaw_md (already XML-wrapped by
        // `get_user_context`) flows into Block 2 verbatim.
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let mut user = make_user("2026/07/28");
        user.nonoclaw_md = "<project_context>\n<project_instructions path=\".nonoclaw/NONOCLAW.md\">\nrules\n</project_instructions>\n</project_context>\n".into();
        let tools: Vec<ToolPromptEntry> = vec![];
        let blocks = build_system_blocks(cwd, &sys, &user, &None, &tools, &None, &None);
        let b2 = &blocks[1].text;
        assert!(b2.contains("<project_context>"));
        assert!(b2.contains("<project_instructions path=\".nonoclaw/NONOCLAW.md\">"));
        assert!(b2.contains("</project_instructions>"));
        assert!(b2.contains("</project_context>"));
    }

    #[test]
    fn refresh_context_block_preserves_memory_as_cached() {
        // Memory renders before the uncached tail block: refresh must
        // preserve the initially rendered bytes verbatim rather than
        // re-rendering it (byte stability even without its own breakpoint).
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let user = make_user("2026/07/28");
        let tools: Vec<ToolPromptEntry> = vec![];
        let memory = Some("bead: work in progress".to_string());
        let initial = build_system_blocks(cwd, &sys, &user, &memory, &tools, &None, &None);
        // Memory block must exist in the initial build.
        assert!(initial.iter().any(|b| b.text.contains("<memory>")));

        // Refresh with different memory — cached blocks (including memory)
        // must be preserved from initial, NOT re-rendered.
        let new_memory = Some("bead: different content".to_string());
        let refreshed = refresh_context_block(&initial, &sys, &user, &new_memory, &None);
        // The cached memory block from initial must be preserved.
        let mem_blocks: Vec<_> = refreshed
            .iter()
            .filter(|b| b.text.contains("<memory>"))
            .collect();
        assert_eq!(mem_blocks.len(), 1, "exactly one memory block");
        assert!(
            mem_blocks[0].text.contains("bead: work in progress"),
            "must preserve original memory"
        );
        assert!(
            !mem_blocks[0].text.contains("different content"),
            "must NOT pick up new memory on refresh"
        );
    }

    // ========================================================================
    // Batch 6 — System Prompt source layering (SYSTEM.md / APPEND_SYSTEM.md)
    // ========================================================================

    #[test]
    fn system_md_override_replaces_base_body() {
        // T6.3 acceptance: when system_md_override is set, Block 1 must NOT
        // contain any of the default BASE sections (identity, code_quality,
        // safety, etc.) — the user's file fully replaces them.
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let mut user = make_user("2026/07/28");
        user.system_md_override = Some("You are CustomBot, a specialised helper.".into());
        let tools: Vec<ToolPromptEntry> = vec![];
        let blocks = build_system_blocks(cwd, &sys, &user, &None, &tools, &None, &None);
        let b1 = &blocks[0].text;
        // Custom body present.
        assert!(b1.contains("You are CustomBot"));
        // Default BASE body gone.
        assert!(!b1.contains("You are NonoClaw"), "default identity leaked");
        assert!(
            !b1.contains("## Code quality"),
            "default code_quality leaked"
        );
        assert!(
            !b1.contains("## Safety and confirmation"),
            "default safety leaked"
        );
        // Environment + tool guidance + tools list still appended on top.
        assert!(b1.contains("# Environment"));
        assert!(b1.contains("Working directory: /proj"));
        assert!(b1.contains("# Tool usage guide"));
        assert!(b1.contains("## Available Tools"));
    }

    #[test]
    fn append_system_md_appended_after_static_sections() {
        // T6.4 acceptance: APPEND_SYSTEM.md content is appended to Block 1.
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let mut user = make_user("2026/07/28");
        user.append_system_md = Some("Always respond in Chinese.".into());
        let tools: Vec<ToolPromptEntry> = vec![];
        let blocks = build_system_blocks(cwd, &sys, &user, &None, &tools, &None, &None);
        let b1 = &blocks[0].text;
        // Default body intact.
        assert!(b1.contains("You are NonoClaw"));
        // Append block present.
        assert!(b1.contains("# Additional instructions (from APPEND_SYSTEM.md)"));
        assert!(b1.contains("Always respond in Chinese."));
    }

    #[test]
    fn cli_append_system_prompt_still_works_alongside_file() {
        // Both `append_system_md` (file) and `append` (CLI option) must appear.
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let mut user = make_user("2026/07/28");
        user.append_system_md = Some("From file.".into());
        let cli_append = Some("From CLI.".to_string());
        let tools: Vec<ToolPromptEntry> = vec![];
        let blocks = build_system_blocks(cwd, &sys, &user, &None, &tools, &cli_append, &None);
        let b1 = &blocks[0].text;
        assert!(b1.contains("From file."));
        assert!(b1.contains("From CLI."));
    }

    #[test]
    fn system_md_override_combined_with_append_system_md() {
        // SYSTEM.md replaces the body; APPEND_SYSTEM.md still appended.
        let cwd = Path::new("/proj");
        let sys = SystemContext::default();
        let mut user = make_user("2026/07/28");
        user.system_md_override = Some("Custom identity.".into());
        user.append_system_md = Some("Extra rule.".into());
        let tools: Vec<ToolPromptEntry> = vec![];
        let blocks = build_system_blocks(cwd, &sys, &user, &None, &tools, &None, &None);
        let b1 = &blocks[0].text;
        assert!(b1.contains("Custom identity."));
        assert!(b1.contains("Extra rule."));
        assert!(!b1.contains("You are NonoClaw"));
    }
}

#[cfg(test)]
mod native_environment_tests {
    use super::*;

    #[test]
    fn all_profiles_present_only_the_guest_working_directory() {
        let cwd = nonoclaw_core::nonoclaw_data_dir()
            .unwrap()
            .join("native-workspaces/todolist");
        for profile in [
            PromptProfile::Full,
            PromptProfile::Ultra,
            PromptProfile::Lean,
            PromptProfile::Minimal,
        ] {
            let blocks = build_system_blocks_with_profile(
                &cwd,
                &Default::default(),
                &Default::default(),
                &None,
                &[],
                &None,
                &None,
                &profile,
            );
            let text = &blocks[0].text;
            assert!(text.starts_with(
                "Environment: Linux, native VM. Working directory: /workspace/todolist"
            ));
            assert!(!text.contains(cwd.to_str().unwrap()));
        }
    }
}
