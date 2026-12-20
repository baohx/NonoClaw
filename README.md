# NonoClaw [English/中文]

A **Rust rewrite** of [Claude Code](https://claude.ai/code) (Anthropic's agent CLI). Full agentic loop, tool dispatch, permission system, session persistence, MCP client/server, a **Web UI** with PWA, an **Electron desktop app** (Linux / Windows), and mobile-to-desktop session sync. Actively developed with an enhanced system prompt, surgical-editing rules, and anti-overengineering patterns.

> **Version**: v0.5.0 | **Goal**: a native CLI coding agent with Apple-style UI, voice input, ECharts/SVG/Mermaid rendering, cross-session memory, multimodal document understanding, **declarative agent graphs** (reusable DAG pipelines with router/gate/checkpoint), **progressive skill disclosure**, **session-pinned MCP tool selection**, **exact BPE tokenization**, **local vector search**, **cache hit-rate visualization**, **high-fidelity DOCX/PDF export**, **AutoDream background memory consolidation**, and **adversarial verification agents**.

NonoClaw 0.5.0 uses QEMU + KVM by default on Linux. Each project keeps its own persistent VM disk. In isolated mode, file and command tools run in the VM, desktop changes sync with the host, and host changes take precedence after a conflict backup. The VM Screen Viewer shows the full desktop. Existing Firecracker disks migrate on first start with a cold backup and automatic recovery if the new guest fails to boot. The application version appears under the top-right More menu.

---

## Table of Contents
- [Quick Start](#quick-start)
- [Features](#features)
- [Technical Transparency & Breathing](#technical-transparency--breathing)
- [Multi-Model & Multi-Provider](#multi-model--multi-provider)
- [Cross-Session Memory (Mneme)](#cross-session-memory-mneme)
- [Platform Differences](#platform-differences-linux-macos-windows)
- [Building the microVM](#building-the-microvm)
- [Permission Modes](#permission-modes)
- [Web UI](#web-ui)
- [Desktop app (Electron)](#desktop-app-electron)
- [Mobile & Remote Access](#mobile--remote-access)
- [Skills & Plugins](#skills--plugins)
- [Agent Profiles](#agent-profiles)
- [Agent Graphs](#agent-graphs)
- [Prompt Templates](#prompt-templates)
- [Project Context Files](#project-context-files)
- [Configuration (settings.json)](#configuration-settingsjson)
- [REST API](#rest-api)
- [CLI Reference](#cli-reference)
- [Architecture](#architecture)
- [中文翻译](#中文翻译)

---

## Quick Start

### Requirements and installation paths

- Rust 1.82+ (`cargo`), Node.js 22.12+ and npm. The installer checks these commands, requires the committed `package-lock.json`, runs `npm ci`, and builds the `nonoclaw` Cargo package with `--locked`.
- An Anthropic API key or a compatible configured endpoint (DeepSeek, GLM, etc.).
- Optional: `ripgrep` for the Grep tool and `cloudflared` for `--tunnel` ([installation guide](https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/downloads/)).

```bash
# Linux/macOS: clone or update the repository, then install.
cd rust
bash install.sh

# Defaults:
#   executable: ~/.local/bin/nonoclaw
#   Web assets: ${XDG_DATA_HOME:-$HOME/.local/share}/nonoclaw/frontend/dist

# Upgrade/reinstall: update the checkout and run the same installer again.
git pull --ff-only
bash install.sh

# Custom locations (spaces are supported). Keep NONOCLAW_DATA_DIR set at runtime
# when using a non-XDG custom data directory.
NONOCLAW_BIN_DIR="$HOME/My Apps/bin" \
NONOCLAW_DATA_DIR="$HOME/My Apps/share/nonoclaw" \
bash install.sh
export PATH="$HOME/My Apps/bin:$PATH"
export NONOCLAW_DATA_DIR="$HOME/My Apps/share/nonoclaw"

# Or select the standard XDG data root (assets go below nonoclaw/frontend/dist).
XDG_DATA_HOME="$HOME/.local/share" bash install.sh

# Windows (separate installer; behavior may differ from install.sh):
powershell -ExecutionPolicy Bypass -File install.ps1
```

### Desktop app (Electron)

`install.sh` optionally builds a bundled desktop application on top of the same
`nonoclaw` backend:

```bash
bash install.sh                     # Includes the Linux desktop shell by default
bash install.sh --verbose           # Stream the full build log
bash install.sh --win               # additionally cross-compile a Windows NSIS installer
                                    # (requires mingw-w64 + wine for rcedit; exe lands in
                                    #  frontend/desktop/release/)
bash install.sh --no-electron       # CLI + Web UI only
```

The installer prints the build log path at startup. If a build step fails, it prints the last 30 lines of that step and exits with the failing command’s status.

On Linux x64 the installer reuses the configured Chromium sandbox when its contents match. On first setup or a helper change it verifies the pinned SHA-256 and uses sudo with system Python 3 to install the helper as root (4755). Review the checksum in `rust/install.sh` when upgrading Electron. Declining sudo leaves CLI and Web available.

Default working directories for the packaged desktop app:

- **Linux**: `~/NonoClaw` (created on first launch)
- **Windows**: the user's home directory (`C:\Users\&lt;name&gt;`)

Sessions are scoped per working directory (same rule as the CLI/Web UI), so the
desktop app always opens the session list belonging to its default working
directory. Passing `--project <dir>` overrides it.

The installer copies the release binary rather than symlinking the Cargo target, stages it in the destination directory for atomic replacement, and verifies both the installed executable and installed `frontend/dist/index.html`. Re-running it safely replaces the previous installation. `NONOCLAW_HOME` controls runtime settings/sessions (default `~/.nonoclaw`); it is separate from the installed Web asset directory.

### First run and Web security

```bash
# Local-only Web UI: loopback is intentionally low-friction.
nonoclaw --serve-http 127.0.0.1:8765 --model MODEL_ID

# Headless CLI.
nonoclaw -p "explain Rust ownership"
```

Binding to a non-loopback address, setting `--public-url`, or enabling `--tunnel` switches WebSocket access to token-required mode. Use the authenticated QR URL generated by the connected desktop UI; do not publish or log that token. For LAN access, bind explicitly and advertise the LAN origin:

```bash
nonoclaw --serve-http 0.0.0.0:8765 --public-url http://192.168.1.42:8765
```

---

## Features

| Category | Details |
|---|---|
| **Agent Loop** | Streaming SSE, auto-retry, multi-turn tool-use/tool-result pairing, **orphan repair** (auto-fix broken tool_use/tool_result pairs), **thinking-block strip** (Bedrock proxy compat), **batched parallel tool execution** (concurrency cap=10) |
| **Cross-Session Memory (Mneme)** | Three-layer: **Facts** (immutable knowledge in `memory/facts/*.md`), **Beads** (task continuity in `memory/beads/*.md`), **Transcript** (per-session JSONL). **Hybrid search** (BM25 + local vector store with character-trigram embeddings + cosine similarity), importance ranking. **Independent memory budget partitions** (beads/facts/wiki/index each have their own token cap). **Session vector index (Layer 3)**: full session transcripts vectorized (i8-quantized, incremental by file fingerprint) for cross-session recall via `Memory session_search`. The `Memory` tool is part of the registry-derived core tool set and is auto-injected into SystemBlock #2 each session. Git-friendly markdown files. Inspired by agentmemory. |
| **AutoDream** | **Idle background memory consolidation** (v0.19): when the user is idle (default ≥10 min), no runs/pending approvals are in flight, and new session material exists, the server launches a headless "dream" run that walks recent transcripts (`session_search`), correlates fragments, distills reusable knowledge into `memory/facts/`, and refreshes the session vector index — the Mneme memory goes from passive recording to active consolidation. Config: `dreamEnabled` (default `true`) / `dreamIdleMinutes` (default `10`). **v0.23.2: Skill-MAS contrastive reward brief + AutoGenesis safe self-evolution** — headroom-gated adaptive triggering (skip dreaming when all outcomes are clean), shadow-pipeline evolution of skills/APPEND_SYSTEM.md (propose to `*.shadow` → outcome-gated commit with versioned snapshots in `.nonoclaw/evolution/history/` and rollback), graph plan artifacts in `.nonoclaw/plans/`, and a static content-hash-gated MCP tool contract at `.nonoclaw/mcp-contract.md`. |
| **LLM Wiki** | Karpathy-style structured knowledge compilation: `wiki/` directory with concepts, entities, comparisons, decisions, sources. `raw/` for immutable source documents. LLM acts as compiler — ingests raw sources, creates/updates interlinked wiki pages. BM25 search + `Memory` tool actions (`wiki_search`, `wiki_ingest`, `wiki_lint`). `wiki/index.md` auto-injected at session start. |
| **System Prompt** | Enhanced with surgical editing rules, 6 named failure modes, anti-overengineering patterns, ToolSearch guidance, **git context in uncached block** (cache survives per-turn), **memory write-back instructions** |
| **Subagent Delegation** | `Agent` tool spawns a full subagent (autonomous, depth=1, non-interactive); `Coordinator` fans out parallel tasks. Both inherit CancellationToken + hooks + events. Child toolset excludes Agent/Coordinator/Graph (no recursion). **Graph tool** runs declarative DAG pipelines. |
| **Agent Graphs** | **Declarative DAG pipelines** in `.nonoclaw/graphs/<name>.md`: YAML frontmatter defines nodes (subagent / LLM router / human gate) and `next` edges; fan-out parallelism + fan-in gathering; router picks branches dynamically; gate pauses for human approval; **checkpoint resume** after interruption. `Graph` tool for dynamic invocation + `/graph` slash command. Covers all 5 Anthropic workflow patterns. |
| **Agent Profiles** | `.nonoclaw/agents/*.md` — pluggable agent personas with custom system prompts (`systemPromptAppend` or **`systemPromptOverride`**), tool allow/deny lists, and permission mode overrides. Referenced by `profile` field in `models[]`. Bundled **verifier profile** (v0.19): an adversarial verification agent whose job is to *break* the implementation — every conclusion must be backed by executed command output (no read-code-PASS), attack-vector checklist (boundaries / concurrency / idempotency / orphan operations), write tools denied, structured VERDICT (PASS/FAIL/INCONCLUSIVE). |
| **Sandbox & ACP** | **Landlock sandbox** (v0.19): Linux LSM backstop for Bash (workspace-write / read-only / strict modes; read-only and strict also block child TCP on Linux 5.19+) with kernel probe + graceful fallback. **ACP server** (v0.19): Agent Client Protocol over stdio (`initialize`/`session`/`new`/`prompt`/`cancel`) — Zed and other ACP clients can drive NonoClaw directly. |
| **File Attachments** | Upload PDF/DOCX/DOC/TXT/MD/PNG/JPG via paperclip, drag-drop, or paste; **auto-OCR** via Mistral/DeepSeek configurable doc models; **direct text extraction** (pdftotext + ZIP XML) skips OCR when possible; **embedded image extraction** (pdfimages + word/media) with per-image OCR descriptions; **ContentBlock::Image injection** for multimodal models |
| **Bash Background** | `run_in_background: true` spawns detached process with disk-persisted output, `<task_notification>` injection on completion |
| **MCP** | Client (`--mcp-config`) + Server (`--mcp-serve`), **MCP prompts → skill bridge**, **session-pinned keyword selection** (advertise only the relevant MCP-tool subset per session so the tools array stays cache-stable; `autoSelectMcp`/`autoSelectMcpTopK`) |
| **Unified Model Profiles** | All models in single `models[]` array with `role` tags (`main`/`doc`/`compact`); `docModel` and `compactModel` reference by name; **per-model contextWindow / maxTokens / charsPerToken**; **compactModel** independent summarization model |
| **Multi-Model** | Model switching via UI dropdown or `/multi` slash command; `/multi` now shows syntax help on error |
| **Permissions** | 8 modes: Default / AcceptEdits / Auto / SandboxWorkspaceWrite / SandboxReadOnly / SandboxStrict / BypassPermissions / Plan — switchable via UI dropdown. **REST API: `GET/POST /api/sessions/:id/permissions`** for external system approval. |
| **Sessions** | JSONL persistence per-cwd, `--resume` / `--continue` / `--list-sessions`, **session naming**, progressive metadata |
| **Context** | **Segments compaction** (keeps last 3 turns verbatim), **two-pass pre-compaction** (async background summarization at 80% threshold), **microCompact** (v0.19: cache-aware aggressive trim of old tool results — 2K threshold, head/tail kept, last 8 messages protected byte-for-byte; pushes autoCompact later without breaking the rolling cache breakpoint), configurable `contextWindow`, **Prompt Caching** with a **cache-stable prefix** (skill bodies load on demand via the `Skill` tool; the MCP subset is pinned per session) and **rolling `cache_control` breakpoints** (v0.19: last-message marker, 4-breakpoint cap, tool blocks marked directly — high cache hit rates on Anthropic-compatible providers), **exact BPE tokenization** via bundled `tiktoken` (OpenAI/DeepSeek/Qwen/Kimi/GLM/Mistral/MiniMax; heuristic fallback for Claude), **independent memory budget partitions** (beads/facts/wiki/index) |
| **Token Efficiency** | **Exact BPE tokenizer** (`tiktoken` 3.8.3, pure-Rust with bundled rank tables — no runtime downloads); **cache hit-rate tracking** (DeepSeek `prompt_cache_hit_tokens` + standard `cached_tokens`); **cache hit-rate visualization** in Insight rail (segmented bar + percentage); **`extra_body` field** for provider-specific cache hints (OpenAI payload only) |
| **Goal Tracking** | Multi-step task plans in `memory/goals/*.md`. Agent self-manages steps, verification criteria, and progress. `Memory goal_create/goal_update/goal_list` actions. |
| **Skills** | `/skill-name` injection, **12 bundled built-in skills**, **dynamic activation** via paths/triggers/file discovery, argument substitution, fork context, usage tracking, hot reload, **progressive disclosure** (only metadata sits in the cached system prefix; the full body loads on demand via the `Skill` tool) |
| **Plugins** | `--plugin-add`, hooks via `.nonoclaw/hooks.json` (**shell + prompt + HTTP**, 12 event types) |
| **Task System** | File-persisted task store, dependency graph, owner assignment, status lifecycle |
| **Web UI** | Bioluminescent dark theme, breathing aurora, file tree, Git pane, Insight accordion, Markdown+KaTeX, **tool card auto-collapse + command preview**, **attachment chips with upload state**, **"Nono" assistant label** |
| **PWA** | Add to Home Screen, offline SW cache, installable on Android/iOS |
| **Mobile Sync** | QR code → shared session → revisioned `MessagesLoaded` snapshots and sequenced run events; stale generations/revisions are rejected and peer snapshots are synchronized after Run/Clear/completion. |
| **Tunnel** | `--tunnel` auto-spawns Cloudflare Tunnel for public HTTPS access; the connected Web UI provides the authenticated mobile URL and QR code |
| **LSP Code Intelligence** | goToDefinition, findReferences, documentSymbol, workspaceSymbol via ripgrep. No language server required. |
| **Export** | Markdown copy + `.md` file download, plus **high-fidelity DOCX/PDF export** (paginated canvas render) from assistant responses |

## Technical Transparency & Breathing

NonoClaw exposes verifiable runtime facts without exposing hidden model reasoning. A single structured `RunEvent` stream feeds the CLI adapter, WebSocket envelopes, redacted trace export, the Technical Trace panel, and the breathing controller. The trace includes requested/actual model, context budget, stream state, tool validation/permission/execution, hooks, retries, compaction, subagents, usage, recovery, and one terminal reason. Prompt bodies, API keys, authorization headers, attachment bodies, and oversized tool payloads stay server-side or are redacted.

The BreathController maps connection and run events to `idle`, `connecting`, `thinking`, `streaming`, `tool`, `waiting`, `compacting`, `subagent`, `success`, `error`, and `reconnecting`. Animation uses continuous interpolation and throttled token energy, pauses when the page is hidden, and honors `prefers-reduced-motion` while retaining text status.

Security boundaries are explicit: localhost remains low-friction, while public/tunnel WebSocket and media access require the generated mobile token; canonical-path checks constrain file operations; uploads are size/type bounded. Full provider traffic logging is disabled by default. Enabling `--log-raw-api` or `NONOCLAW_RAW_API_LOG=1` writes complete, **unredacted** request bodies, raw SSE responses, and usage summaries under `.nonoclaw/logs/api/`; authorization headers/API keys are excluded, but prompts and provider payloads remain sensitive.

Reference data shown in Insight is generated from authoritative owners: tools from `ToolRegistry`, CLI arguments and help groups from Clap's `Cli` definition, runtime environment entries from the CLI backend, and top-level settings fields from `ResolvedConfig` metadata. CLI Reference shows the positional prompt, defaults, possible values, repeatability/delimiters, safety notes, grouped common recipes, and a collapsed Advanced area for integrations, diagnostics, and environment variables. `nonoclaw --help` remains the command-line source of truth.

---

## Multi-Model & Multi-Provider

All models live in a single `models[]` array with `role` tags — main conversation models, document-processing models, and compaction models:

```json
{
  "models": [
    {
      "name": "deepseek-v4-pro",
      "label": "DeepSeek V4",
      "baseUrl": "https://api.deepseek.com/anthropic",
      "apiKey": "sk-xxxx",
      "role": ["main"],
      "default": true,
      "contextWindow": 1048576,
      "maxTokens": 8192,
      "charsPerToken": 3,
      "reasoningEfforts": ["low", "high", "max"]
    },
    {
      "name": "claude-sonnet-4-5-20250929",
      "label": "Claude Sonnet 4.5",
      "baseUrl": "https://api.anthropic.com",
      "apiKey": "sk-ant-zzzz",
      "role": ["main", "compact"],
      "contextWindow": 200000,
      "maxTokens": 8192,
      "charsPerToken": 4,
      "reasoningEfforts": ["low", "medium", "high", "max"]
    },
    {
      "name": "mistral-ocr-latest",
      "label": "Mistral OCR",
      "baseUrl": "https://api.mistral.ai",
      "apiKey": "sk-mistral-xxxx",
      "role": ["doc"]
    }
  ],
  "docModel": "mistral-ocr-latest",
  "compactModel": "claude-sonnet-4-5-20250929"
}
```

**Model roles**:
| Role | Purpose | UI Dropdown |
|------|---------|:-----------:|
| `main` (or absent) | Conversation model | ✅ Yes |
| `doc` | Document-processing (OCR / vision) | ❌ No |
| `compact` | Summarization / compaction | ❌ No |

A model can have multiple roles — e.g. `["main", "compact"]` for a model that serves both conversation and summarization.

**Per-model fields**: `contextWindow` (total tokens), `maxTokens` (output limit), `charsPerToken` (tokenizer estimate) — override global defaults per model.

**Runtime switching**: The status bar model name becomes a dropdown (when 2+ `main` models configured). Switching rebuilds the API `Client` per-run — no restart.

**`/multi` slash command**: Compare answers from multiple models:
```
/multi deepseek-v4-pro,glm-5.2 compare Rust and Go error handling
```
Sends the prompt to both models sequentially, labels each response with the model name. Shows syntax help on malformed input.

### Document Processing (File Attachments)

Click the paperclip (📎), drag files, or paste to upload. Supported: PDF, DOCX, DOC, TXT, MD, PNG, JPG.

**Processing pipeline**:
```
Upload
├─ TXT/MD → direct read
├─ PDF    → pdftotext (text) + pdfimages (embedded) → OCR if scanned
├─ DOCX   → ZIP XML <w:t> (text) + word/media/ (embedded) → OCR if sparse
└─ Images → DeepSeek OCR 2 (tiled) or Mistral OCR
```

**Doc model providers** (`provider` auto-inferred from model name):
| Provider | Model Name Pattern | API Format |
|----------|-------------------|------------|
| `mistral_ocr` | contains `mistral` | `POST /v1/ocr` |
| `deepseek_ocr` | contains `deepseek`+`ocr` | `POST /v1/chat/completions` (tiled) |
| `generic_vision` | anything else | `POST /v1/chat/completions` |

Embedded images are OCR'd individually so text-only models (DeepSeek V4) can "see" them as inline descriptions. Multimodal models (Sonnet) receive both `ContentBlock::Image` blocks and OCR text.

---

## Cross-Session Memory (Mneme)

NonoClaw features a three-layer memory system inspired by [agentmemory](https://github.com/rohitg00/agentmemory). Every session starts with the previous session's knowledge and task state injected into context — no more "starting fresh" and re-explaining everything.

### Architecture

```
┌──────────────────────────────────────────────────────────┐
│ Layer 3: TRANSCRIPT — per-session JSONL (automatic)      │
│   ~/.nonoclaw/projects/<cwd>/sessions/<uuid>.jsonl      │
├──────────────────────────────────────────────────────────┤
│ Layer 2: BEADS — task continuity (survives sessions)     │
│   <cwd>/.nonoclaw/memory/beads/*.md                      │
│   Active tasks, blocked items, progress trackers.        │
├──────────────────────────────────────────────────────────┤
│ Layer 1: FACTS — immutable knowledge (permanent)         │
│   <cwd>/.nonoclaw/memory/facts/*.md                      │
│   Conventions, preferences, decisions, bug patterns.     │
└──────────────────────────────────────────────────────────┘
```

### Facts (`memory/facts/*.md`)

One markdown file per immutable fact with YAML frontmatter. Types: `preference`, `convention`, `decision`, `architecture`, `bug`. Facts are **never deleted** — wrong ones get `superseded_by` pointing to the replacement.

```markdown
---
name: pip-use-tsinghua-mirror
title: Use Tsinghua mirror for pip installs
type: preference
importance: 0.9
confidence: 0.95
tags: [python, pip, china]
---

Always use pip install -i https://mirrors.tuna.tsinghua.edu.cn/pypi/web/simple
when installing Python packages.
```

### Beads (`memory/beads/*.md`)

Each bead tracks one active task across sessions. Status: `todo` → `in_progress` → `blocked` → `done`.

```markdown
---
id: bead-abc123
title: Fix login timeout in production
status: in_progress
priority: 8
session: abc123
---

## Progress
- [x] Reproduced in staging
- [ ] Root cause: connection pool exhaustion
- [ ] Implement circuit breaker

## Blockers
None.
```

### Memory Tool

| Action | Description |
|--------|-------------|
| `Memory search <query>` | BM25 search over all facts, ranked by relevance × importance |
| `Memory save` | Create or update a fact (name, title, type, importance, tags) |
| `Memory forget <name>` | Mark a fact as superseded |
| `Memory beads` | List all active (non-done) beads, sorted by priority |
| `Memory bead_save` | Create or update a task bead |
| `Memory bead_done <id>` | Mark a bead as completed |

The model can also use standard `Read`/`Write`/`Edit` tools directly on `memory/` files.

### Context Injection

At session start, `SystemBlock #2` (uncached) automatically includes:

```
## Active Tasks (beads)
◌ Fix login timeout [priority 8]
  Investigating connection pool issue...

## Key Facts
- **pip-use-tsinghua-mirror** (preference): Use Tsinghua mirror for pip
- **rust-edition-2024** (convention): New projects use Rust 2024
```

Active beads (max 5) + top important facts (max 10). Capped at 50KB total.

### Example Session Flow

```
SESSION 1 — Discovery
  You:   "pip install 太慢了"
  Nono:  "网络问题。记住用清华源可以吗？"
  You:   "好"
  Nono:  → Memory save: pip-use-tsinghua-mirror.md
         → Memory bead_save: 优化 pip 安装速度

SESSION 2 — Next Day (automatic resume)
  [System prompt already contains:]
    ◌ 优化 pip 安装速度 [done, session 1]
    - pip-use-tsinghua-mirror (preference)

  You:   "装一个 requests 库"
  Nono:  "pip install -i https://mirrors.tuna.tsinghua.edu.cn/pypi/web/simple requests"
         ↑ 自动用了清华源，不需要你再提醒

SESSION 3 — One Week Later
  You:   "这个项目之前遇到过什么网络问题？"
  Nono:  → Memory search: "network pip mirror"
         返回 pip-use-tsinghua-mirror 事实，告诉你历史上下文
```

---

## LLM Wiki (Structured Knowledge Compilation)

NonoClaw integrates Karpathy's LLM Wiki pattern — the LLM acts as a **compiler** that transforms raw source documents into structured, interlinked Markdown wiki pages. Knowledge compounds over time instead of being re-retrieved from scratch on every query.

### Architecture

```
.nonoclaw/
├── wiki/              ← LLM-maintained structured knowledge
│   ├── WIKI.md        ← Schema + writing conventions (read first)
│   ├── index.md       ← Catalog of all wiki pages
│   ├── log.md         ← Append-only ingest log
│   ├── concepts/      ← "How does X work?"
│   ├── entities/      ← "What is X?" (components, APIs, tools)
│   ├── comparisons/   ← "X vs Y?"
│   ├── decisions/     ← "Why did we choose X?"
│   └── sources/       ← Per-source summaries
└── raw/               ← Immutable source documents (never modified)
    ├── articles/      ← Web articles, papers, gists
    └── notes/         ← Personal notes, meeting minutes
```

### Three Operations

| Operation | Tool Action | Description |
|-----------|-------------|-------------|
| **Ingest** | `Memory wiki_ingest <source_path>` | Read a raw source, create/update 5-15 wiki pages, update index and log |
| **Query** | `Memory wiki_search <query>` | BM25 search over all wiki pages, ranked by relevance × confidence |
| **Lint** | `Memory wiki_lint` | Find untagged pages, unsourced claims, low-confidence information |

### Wiki Page Format

Every page uses standardized YAML frontmatter:

```markdown
---
title: "Prompt Caching Strategy"
type: concept
domain: nonoclaw
summary: "How NonoClaw uses Anthropic ephemeral cache"
confidence: high
tags: [prompt, cache, performance]
sources: [anthropic-cache-docs]
---

# Prompt Caching Strategy

## What
NonoClaw places cache_control on SystemBlock #1 and the last tool
definition. This caches ~10K tokens across turns.

## Why
...

## Related
- [[tool-execution]] — tools are also cached
```

### Why Wiki Instead of RAG

| RAG | LLM Wiki |
|-----|----------|
| Re-reads raw documents every query | Compile once, query forever |
| Fragmented chunks, lost context | Whole pages, human-readable |
| No cross-document synthesis | Cross-references via `[[wikilinks]]` |
| Embeddings + vector DB required | Markdown + BM25, zero dependencies |
| Knowledge doesn't compound | Each new source benefits from all prior knowledge |

Inspired by [Andrej Karpathy's LLM Wiki pattern](https://github.com/karpathy/llm-wiki) (April 2026) and [WikiMind](https://github.com/HAL-9909/llm-wikimind).

---

## Platform Differences (Linux / macOS / Windows)

| Capability | Linux | macOS | Windows |
|---|---|---|---|
| Bash tool shell | `bash` (falls back to `sh` when absent, e.g. Alpine) | `bash` (falls back to `sh`) | `cmd /C` |
| Sandbox (`sandbox-workspace-write` / `sandbox-read-only` / `sandbox-strict`) | Landlock (kernel probe + graceful fallback to normal permission checks; child TCP blocked for read-only/strict on Linux 5.19+) | Seatbelt via `sandbox-exec` (degrades to normal permission checks when unavailable) | Not available; modes degrade to normal permission checks |
| Raw API log viewing (`/api/logs/raw`) | Handle-relative dirfd backend (`/proc/self/fd`) | Handle-relative dirfd backend (`fdopendir` snapshot) | Unsupported |
| Atomic log evolution (no-clobber / swap) | `renameat2` (`RENAME_NOREPLACE` / `RENAME_EXCHANGE`) | `renameatx_np` (`RENAME_EXCL` / `RENAME_SWAP`) | Unsupported |
| Shell profile isolation | `--noprofile --norc` | `--noprofile --norc` | N/A (cmd) |
| Installer | `install.sh` (XDG paths) | `install.sh` (XDG paths) | separate installer; behavior may differ |

---

## Building the microVM

The optional microVM subsystem gives the agent a disposable Linux machine (real
Chromium + CDP, SSH shell, shared `/workspace`). The base image is **not** shipped
in git — you build it once from a Debian cloud image.

Prerequisites (all platforms):
1. **docker** — the image build and the Linux runtime jailer both use it.
2. Two large files placed in `release/vm/` (neither is tracked in git; URLs are
   in the header of `scripts/vm/build-image.sh`):
   - `debian-12-nocloud.qcow2` — [Debian 12 nocloud amd64 cloud image](https://cloud.debian.org/images/cloud/bookworm/latest/debian-12-nocloud-amd64.qcow2)
   - `vmlinux-fc.bin` — Firecracker CI **uncompressed ELF** kernel, e.g.
     `https://s3.amazonaws.com/spec.ccfc.min/firecracker-ci/v1.10/x86_64/vmlinux-6.1.102`
     (the Debian bzImage will **not** boot — Firecracker's loader rejects it).

Build the shared assets:
```bash
bash scripts/vm/build-image.sh
# outputs to ~/.nonoclaw/vm/: kernel.img, initrd.img, rootfs-bare.ext4, ssh_key{,.pub}
```

No Linux host / docker? Run the **VM image** workflow (Actions → *VM image* →
Run workflow, file `.github/workflows/vm-image.yml`); it performs the same
build on an ubuntu runner and uploads `~/.nonoclaw/vm/` as an artifact —
download and extract into your home `~/.nonoclaw/vm/`. Works from any OS.

### macOS runtime

macOS runs microVMs with QEMU (Hypervisor.framework accel; fully unprivileged —
no docker needed at runtime), so you only need `qemu-system-x86_64` on PATH.
On **macOS 12 (Intel)** Homebrew no longer provides bottles; see
`scripts/vm/macos-qemu-launcher/README.md` for extracting QEMU 9.1.2 (hvf
included) from the UTM 4.6.3 bundle with a tiny dlopen launcher.

Build the image on Linux with privileged Docker. In VM mode, the desktop/web backend starts the selected project's guest automatically, stops the previous guest on project switch and stops the current one on normal exit. Disks persist across sessions.
Use `VmBrowser` for websites and `VmDesktop` for graphical applications. Bash and project file tools run in the guest without automatic host fallback. QEMU uses isolated workspaces automatically.

QEMU is the default. On Linux install `qemu-system-x86_64` and enable access to `/dev/kvm`. To switch back on Linux, set `vm.backend` to `firecracker` in `~/.nonoclaw/settings.json` and restart the guest. Keep `vm.workspaceMode` set to `isolated` to retain the same workspace layout. Switching in either direction requires Docker for the Firecracker check. Each switch on a stopped guest saves a full cold copy under `~/.nonoclaw/projects/<project>/vm/.backend-backups/<name>/<uuid>/`, then boots the current disk, including later edits. Failed trial boots restore the previous disk and metadata once the guest is offline. Allow space for the backup and an additional disk for recovery. Backups are retained until removed manually.
In isolated mode, save files in the active default VM under `/workspace/<project>`. The desktop/Web backend checks both copies periodically, including when the viewer is closed. It waits for two matching scans before copying background changes. Tool calls and normal shutdown also reconcile changes. Only saved regular files sync. Symlinks, sensitive paths, `.git`, `.nonoclaw`, `node_modules`, `target`, `release`, `.cache`, `coverage` and `.next` are excluded.

Before a VM tool runs, NonoClaw synchronizes the project. Changes made only in the VM still flow back to the host. If both sides diverge, the host wins, including host deletions. NonoClaw first saves the available copies and `info.json` under the instance’s `conflicts/<id>/`. It handles old conflicts and guest-only files on first adoption the same way. If backup or synchronization fails, the tool stops before using stale files.

Platform differences:

| | Build image | Runtime backend | Notes |
|---|---|---|---|
| **Linux + KVM** | native (docker) | **QEMU + KVM** | optional Firecracker via Docker |
| **Linux, no KVM** | native (docker) | unavailable | KVM required |
| **macOS** | not supported — pre-build on a Linux host, then copy `~/.nonoclaw/vm/` over | **QEMU** (Hypervisor.framework accel, user-mode net + hostfwd; fully unprivileged) | shares the same ext4/kernel assets |
| **Windows** | not supported | none (no VM backend) | use WSL2 as a Linux target |

---

## Permission Modes

All eight modes are switchable at runtime via the UI dropdown. The CLI presents canonical kebab-case values; existing camelCase settings/API values remain accepted as compatibility aliases.

| Canonical CLI value | Compatibility alias | Behavior |
|---|---|---|
| `default` | — | Auto-allow configured/read-only operations; request approval for other tools |
| `accept-edits` | `acceptEdits` | Auto-allow file edits; other operations such as Bash can still require approval |
| `auto` | — | Auto-approve operations permitted by the rule engine/classifier |
| `sandbox-workspace-write` | `sandboxWorkspaceWrite` | On supported Linux systems, allow writes inside the workspace under Landlock; outside writes still require approval |
| `sandbox-read-only` | `sandboxReadOnly` | Apply a read-only Landlock posture; writes are denied. On Linux 5.19+ the Bash child's TCP (bind/connect) is also blocked |
| `sandbox-strict` | `sandboxStrict` | Strictest posture: Landlock reads are narrowed to the workspace + essential system paths (`/usr`, `/bin`, `/lib`, …), writes are denied, and child TCP is blocked (Linux 5.19+). macOS uses a matching `(deny default)` Seatbelt profile |
| `bypass-permissions` | `bypassPermissions` | Skip permission prompts (`--dangerously-skip-permissions`); trusted isolated workspaces only |
| `plan` | — | Read-only planning posture; writes are hard-denied |

```bash
nonoclaw --permission-mode sandbox-read-only "audit this repository"
```

`--dangerously-skip-permissions` conflicts with an explicit `--permission-mode`. Landlock modes require kernel support and degrade to the normal permission checks when unavailable.

Also configurable via `settings.json` (camelCase remains the wire/config spelling):
```json
{ "permissions": { "defaultMode": "sandboxWorkspaceWrite" } }
```

**REST API** (v0.10+): `GET /api/sessions/:id/permissions` lists pending permission requests; `POST /api/sessions/:id/permissions/:request_id` approves or denies. Enables CI/CD pipelines and webhooks to manage agent permissions without an active WebSocket connection.

---

## Web UI

Start with `--serve-http 127.0.0.1:8765` and open the browser.

### Layout (three-column)
```
┌─ StatusBar ─────────────────────────────────────────────────┐
│ «NonoClaw»  [model▾] [mode▾]  tokens · session  ◰ theme ● │
├──────┬──────────────────────────────────┬───────────────────┤
│ FILE │  chat (Markdown + KaTeX)         │ INSIGHT accordion
│ TREE │  ─────────────────────           │  ▸ Tools (registry-derived)
│      │  message bubbles                │  ▸ MCP servers
│──────│  user/assistant/tool cards      │  ▸ Models
│ GIT  │                                  │  ▸ Skills
│pane  │  ┌─ composer ─── [send↗] ───┐  │  ▸ Hooks
│      │  └───────────────────────────┘  │  ▸ Slash cmds
│      │                                  │  ▸ Docs & config
│      │                                  │  ▸ CLI reference
│      │                                  │  ▸ Project
└──────┴──────────────────────────────────┴───────────────────┘
```

### Key UI Features
- **Breathing background** — aurora orbs pulse in rhythm with token-stream velocity
- **14 themes** — Biolume / Amber / Meadow / Crimson / Teal / Gold / Aqua / Scarlet / Ember / Frost / Indigo / Burgundy / Espresso / Navy — dark-mode auto-detection, per-theme aurora palette
- **File tree** — click file → open in OS default editor; Shift+click → VS Code
- **Git pane** — branch, ahead/behind, staged/modified/untracked counts, recent commits (click → `git show` modal), filter by author/subject
- **Insight accordion** — Tools (click → expand input schema + prompt preview), MCP servers, Models, Skills, Hooks, Slash commands, Docs & config (clickable to edit), CLI reference, Project info
- **Markdown rendering** — GFM tables, KaTeX math (inline `$...$` and block `$$...$$`), syntax highlighting
- **Copy & Export** — copy assistant response as Markdown; download as `.md` file

### /slash commands (type in composer)
| Command | Description |
|---|---|
| `/clear` | Reset conversation (memory + disk) |
| `/compact` | Summarise long context |
| `/skill-name` | Inject a skill's instructions into system prompt (with args: `/deploy prod main`) |
| `/multi model1,model2 <prompt>` | Compare answers from multiple models |
| `/graph <name> k=v ...` | Pre-execute a declarative agent graph and inject its result |
| `/rename <title>` | Set a custom session title |

---

## Mobile & Remote Access

### QR Code + Session Sync

1. Desktop: `nonoclaw --serve-http 127.0.0.1:8765` → click ◰ in status bar → QR code appears
2. Phone scans QR (same LAN or tunnel) → browser opens with `?token=...&session=...`
3. Phone joins the **same session** as desktop — shared `SessionHandle`, real-time `MessagesLoaded` broadcast
4. "Add to Home Screen" → standalone PWA app

### Cloudflare Tunnel (`--tunnel`)

```bash
# One-time: install cloudflared
curl -L https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-amd64 -o ~/bin/cloudflared
chmod +x ~/bin/cloudflared

# Start with tunnel:
nonoclaw --serve-http 127.0.0.1:8765 --tunnel
```

What happens:
1. NonoClaw auto-spawns `cloudflared tunnel --url http://127.0.0.1:8765`
2. Captures the `*.trycloudflare.com` URL from cloudflared's output
3. Sets `public_url` automatically — the connected Web UI provides the authenticated tunnel URL and QR code

Phone can access NonoClaw from any network (4G/5G, different WiFi, abroad) — no port forwarding, no public IP needed.

### Session Sync Logic

```
Desktop connects → shared_sid = most-recent-session → registry["abc123"]
Mobile scans QR    → shared_sid = "abc123" from URL → registry["abc123"].txs += phone

Desktop sends Run → events stream to desktop only
                 → after Done: MessagesLoaded broadcast to phone
                 → phone UI updates automatically
```

---

## Skills & Plugins

### Skills (`/skill-name`)

Create `.nonoclaw/skills/<name>/SKILL.md` with YAML frontmatter:

```markdown
---
name: deploy
description: Deploy the project to production
argument-hint: "<env> <branch>"
arguments: [env, branch]
paths: [deploy/**]
triggers: ["deploy|ship|release"]
when_to_use: when the user asks to deploy or ship code
allowed-tools: [Bash, Read, Write]
context: fork
---
# Deploy
Run `./deploy.sh --env=$1 --branch=$2`
```

**Progressive disclosure:** only skill metadata (name + description + `when_to_use`) sits in the cached system prefix; the full body loads on demand when the model calls the `Skill` tool (or immediately on an explicit `/skill-name`). This keeps the cold prefix small and the prompt cache stable across turns and skill activations. The 12 bundled built-in skills (e.g. `code-review`, `init`, `security-review`) follow the same pattern.

#### Supported Frontmatter Fields (v0.2.0)

| Field | Description |
|---|---|
| `name` | Skill name (used as `/name`) |
| `description` | One-line purpose |
| `paths` | Glob patterns — skill auto-activates when matching files are read/written/edited |
| `triggers` | Regex patterns — skill auto-activates when user input matches |
| `when_to_use` | NL guidance injected into system prompt |
| `allowed-tools` | Restrict which tools the skill can use |
| `argument-hint` | CLI usage hint shown in autocomplete |
| `arguments` | Positional argument names for `$1`, `$2` substitution |
| `version` | Skill version string |
| `model` | Override model when skill is active |
| `disable-model-invocation` | If true, model cannot auto-invoke — slash-command only |
| `user-invocable` | Whether `/name` is available (default: true) |
| `context` | `"fork"` spawns isolated sub-agent; otherwise inline |
| `agent` | Agent type when context is `"fork"` |
| `effort` | Thinking effort level (`low`/`medium`/`high`) |
| `shell` | Shell override (`bash`/`powershell`) |

#### Dynamic Activation (CC-compatible)

Skills aren't just static `/name` commands — they activate dynamically:

| Mechanism | How it works |
|---|---|
| **`paths`** | After Read/Write/Edit touches a matching file, the skill auto-activates (gitignore-style glob matching) |
| **`triggers`** | User input regex match → skill auto-loads before the first turn |
| **File discovery** | Walking up from operation file paths discovers nested `.nonoclaw/skills/` directories mid-session |
| **Conditional** | Skills with `paths` are deferred until matching files are touched (reduces system prompt bloat) |

#### Argument Substitution
Skill bodies support CC-compatible variable expansion:
- `$1`, `$2` — positional arguments from `/name arg1 arg2`
- `$ARGUMENTS` — raw argument string
- `$ARGUMENTS[0]`, `$ARGUMENTS[1]` — indexed access
- `${NONOCLAW_SKILL_DIR}` — skill's own directory path
- `${NONOCLAW_SESSION_ID}` — current session UUID

#### Bundled Skills (12 built-in)
Always available without disk scanning: `verify`, `simplify`, `debug`, `remember`, `loop`, `update-config`, `keybindings-help`, `claude-api`, `code-review`, `init`, `review`, `security-review`

#### Usage Tracking
Skill invocations are persisted to `~/.nonoclaw/skill-usage.json` with 7-day half-life decay — frequently used skills rank higher in listings.

#### Hot Reload
Edit `SKILL.md` on disk → changes reflected within 500ms via `notify` file watcher (no restart needed).

### Plugins

```bash
nonoclaw --plugin-add /path/to/plugin      # local dir
nonoclaw --plugin-add https://github.com/... # git URL
```
Installed to `~/.nonoclaw/plugins/`. Skills contributed by plugins are auto-discovered.

### Hooks (`.nonoclaw/hooks.json`)

Three hook kinds supported — **shell command**, **LLM prompt evaluation**, and **HTTP POST**:

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "Bash*", "command": "scripts/guard.sh" }
    ],
    "PostToolUse": [
      { "matcher": "*", "command": "notify-send", "args": ["done"] },
      { "matcher": "Write", "prompt": { "model": "claude-haiku-4-5", "timeout_secs": 30 } },
      { "matcher": "*", "http": { "url": "https://hooks.example.com/cc", "headers": { "X-Token": "${HOOK_TOKEN}" } } }
    ]
  }
}
```

| Hook Type | Behavior |
|---|---|
| **Shell** (`command` + `args`) | Executes a subprocess; `PreToolUse` non-zero exit → blocks the tool call |
| **Prompt** (`prompt`) | Calls a small model (Haiku) with the hook context, enforces JSON schema `{ ok, reason? }` |
| **HTTP** (`http`) | POSTs JSON payload to URL, supports env-var interpolation in URL/headers |

**12 event types**: `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `Notification`, `UserPromptSubmit`, `SessionStart`, `SessionEnd`, `Stop`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`

---

## Agent Profiles

Agent Profiles (`~/.nonoclaw/agents/<name>.md` 或 `.nonoclaw/agents/<name>.md`) 提供可插拔的角色配置，控制 Agent 的行为、工具权限和系统提示词。

```markdown
---
name: code-reviewer
description: 专注于代码审查的 Agent
systemPromptAppend: |
  你是代码审查专家。只做审查，不做修改。
  对每个文件输出：1. 潜在 Bug 2. 样式问题 3. 性能优化建议
toolsAllow: [Read, Grep, Glob, LSP]
toolsDeny: [Bash, Write, Edit]
permissionMode: plan
---
```

在 `models[]` 中通过 `profile` 字段引用：
```json
{ "name": "claude-sonnet-4-5", "profile": "code-reviewer", ... }
```

应用 profile 后，该模型的 Agent 会自动应用工具限制、权限模式和提示词。

**两种 prompt 控制**（v0.10+）：
- `systemPromptAppend` — 在默认系统提示词基础上**追加**内容
- `systemPromptOverride` — **完全替换**子 Agent 系统提示词（非空时忽略 `systemPromptAppend`）

适用于高度专业化的子 Agent（如"代码审查专用"、"测试生成专用"）。

---

## Agent Graphs

**声明式编排图**——将 Agent 多步工作流定义为可复用、可审计、可版本化的文件产物，覆盖 Anthropic 全部 5 种 workflow 模式：prompt chaining / routing / parallelization / orchestrator-workers / evaluator-optimizer。

### 图定义（`.nonoclaw/graphs/<name>.md`）

```markdown
---
name: research
description: 调研 → 分析 → 报告
version: 1
start: gather
max_steps: 20
state:
  topic: ""                     # 输入参数
nodes:
  gather:
    profile: researcher         # 可选 agent profile
    prompt: "调研 {topic} 并返回结构化要点。"
    next: analyze               # 单个后继；列表 = fan-out
  analyze:
    prompt: "基于 {gather} 分析，给出结论。"
    next: decide
  decide:
    kind: router                # LLM 路由：回复必须是某个分支名
    prompt: "根据进展选择下一步。"
    branches: [draft, rewrite]
  draft:
    prompt: "起草方案。"
    next: review
  review:
    kind: gate                  # 人工审批（Continue / Abort）
    prompt: "方案需要人工确认。"
    next: report
  report:
    prompt: "汇总最终报告。"
    end: true                   # 终止节点
---
```

### 执行语义

```
Kahn 拓扑 + 动态边（数据流 DAG）
  ├─ fan-out: 多后继并行执行（就绪批并发）
  ├─ fan-in:  等所有确定性前驱完成
  ├─ router:  子 agent 回复规范化匹配 branches → 仅激活所选分支
  ├─ gate:    QuestionResolver.ask()（Continue / Abort）；headless 默认继续
  ├─ checkpoint: 每节点原子写入 .checkpoints/<name>.json
  ├─ resume:  版本匹配时跳过已完成节点，重放分支选择
  └─ 防递归:  子 agent registry 移除 Agent/Coordinator/Graph
```

### 触发方式

| 方式 | 用法 | 说明 |
|---|---|---|
| `Graph` 工具 | `{"graph":"research","args":{"topic":"AI"}}` | 主 agent 动态调用（需权限审批） |
| `/graph` 命令 | `/graph research topic=AI` 或 `/graph research {"topic":"AI"}` | 预执行后注入结果，LLM 继续 |

### Prompt 模板

节点 prompt 中 `{var}` 引用图级 state：输入参数（`{topic}`）、前驱节点输出（`{gather}`、`{analyze}`）都可直接嵌入。

---

## Prompt Templates

类似 slash command 别名系统——`/name args` 自动展开为预定义模板。配置目录：`.nonoclaw/prompts/*.md`（项目级优先于 `~/.nonoclaw/prompts/`）。

```markdown
---
argument-hint: "issue numbers"
---
Review this PR. Focus on $@.
```

输入 `/pr 123 456` → 自动展开为 `Review this PR. Focus on 123 456.`

**变量语法**：`$1`, `$2`（位置参数）、`$@` / `$ARGUMENTS`（全部参数）、`${N:-default}`（默认值）、`${@:N}`（切片）。

---

## Project Context Files

NonoClaw 从多个文件加载项目上下文，在 system prompt 中以 `<project_context>` XML 标签注入：

| 文件 | 路径 | 作用 |
|---|---|---|
| `NONOCLAW.md` | `.nonoclaw/NONOCLAW.md` / `~/.nonoclaw/NONOCLAW.md` | 项目约定、架构决策、依赖说明 |
| `NONOCLAW.local.md` | `.nonoclaw/NONOCLAW.local.md` | 本地覆盖（应加入 `.gitignore`） |
| `rules/*.md` | `.nonoclaw/rules/` / `~/.nonoclaw/rules/` | 按文件名排序拼接的规则集 |
| `SYSTEM.md` | `.nonoclaw/SYSTEM.md` / `~/.nonoclaw/SYSTEM.md` | **完全替换**默认系统提示词主体（谨慎使用） |
| `APPEND_SYSTEM.md` | `.nonoclaw/APPEND_SYSTEM.md` / `~/.nonoclaw/APPEND_SYSTEM.md` | **追加**内容到系统提示词末尾 |

**三层优先级**：`SYSTEM.md`（替换 BASE 主体）> `NONOCLAW.md`（项目上下文）> `APPEND_SYSTEM.md`（追加）

**--add-dir PATH**：CLI 参数可额外指定附加目录的 `NONOCLAW.md` 搜索路径。

---

## Configuration (settings.json)

A committed, minimal, ready-to-copy example lives at **[`settings.min.json`](settings.min.json)**
in the repository root: DeepSeek model trio, STT (`elevenlabsApiKey`), OCR
(`docModel`), Brave/Firecrawl keys, a few MCP servers, and provider billing —
with every secret replaced by `RANDOM_*_REPLACE_ME` placeholders. Copy it to
`~/.nonoclaw/settings.json` on a new machine, fill in real keys, and go:

```bash
cp settings.min.json ~/.nonoclaw/settings.json
# edit: replace RANDOM_*_REPLACE_ME with real keys
```

Full example at `~/.nonoclaw/settings.json`:

```json
{
  "model": "deepseek-v4-pro",
  "contextWindow": 1048576,
  "maxTokens": 8192,
  "env": {
    "ANTHROPIC_API_KEY": "sk-xxxx",
    "ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic",
    "BRAVE_API_KEY": "your-brave-key"
  },
  "models": [
    {
      "name": "deepseek-v4-pro", "label": "DeepSeek V4",
      "baseUrl": "https://api.deepseek.com/anthropic",
      "apiKey": "sk-xxxx", "default": true
    },
    {
      "name": "glm-5.2", "label": "GLM 5.2",
      "baseUrl": "https://open.bigmodel.cn/api/anthropic",
      "apiKey": "sk-yyyy"
    }
  ],
  "mcpServers": {
    "my-server": { "command": "npx", "args": ["-y", "@scope/mcp-server"] }
  },
  "permissions": {
    "defaultMode": "auto",
    "allow": ["Bash(cargo build:*)"],
    "deny": ["Bash(sudo:*)"]
  },
  "compactThreshold": 80000,
  "autoCompact": true
}
```

### Top-level fields

| Field | Description |
|---|---|
| `model` | Default model (used when `models[]` is absent) |
| `contextWindow` | Global context window (overridden by per-model `contextWindow`) |
| `maxTokens` | Global max output per turn (overridden by per-model `maxTokens`) |
| `charsPerToken` | Global chars-per-token estimator (default 4; overridden per-model) |
| `maxTurns` | Maximum agent turns per run (default 99999, i.e. effectively unlimited) |
| `promptProfile` | System-prompt profile: `"full"` (default) or `"minimal"` (~60% smaller, keeps identity+safety+task-completion only) |
| `env` | Configuration inputs and `$ENV` references resolved server-side; existing process values take precedence without mutating process state |
| `models[]` | All model profiles: `name`, `label`, `baseUrl`, `apiKey`, `role[]`, `default`, `contextWindow`, `maxTokens`, `charsPerToken`, `profile`, `apiFormat`, `billingProvider`, `reasoningEfforts` |
| `models[].reasoningEfforts` | Reasoning-effort dial offered for that model in the composer (`model → effort → mode`), in display order; omit to hide the picker. Values are provider-native and serialized per `apiFormat` (`output_config.effort` for Anthropic, `reasoning_effort` for OpenAI Chat, `reasoning.effort` for Responses, `thinkingConfig.thinkingLevel` for Gemini). A chosen level that the active model does not declare is dropped with a warning instead of reaching the provider. |
| `docModel` | Model name reference (or inline config) for document processing (OCR) |
| `compactModel` | Model name reference for auto-compaction summarization |
| `mcpServers` | MCP server configs: `command`, `args`, `env` |
| `permissions.defaultMode` | `default` / `acceptEdits` / `auto` / `bypassPermissions` / `plan` |
| `permissions.allow` | Tool patterns to always allow |
| `permissions.deny` | Tool patterns to always deny |
| `compactThreshold` | Auto-compact trigger (estimated tokens); defaults to `contextWindow × 75%` when set |
| `compactMaxTokens` | Compaction summarizer output cap (default 4096; increase for long conversations) |
| `autoCompact` | Enable/disable auto-compaction (default `true`) |
| `autoSelectMcp` | Narrow advertised MCP tools to a keyword-relevant subset, pinned per session for a cache-stable tools array (default `true`) |
| `autoSelectMcpTopK` | Cap on advertised MCP tools once narrowing applies (default `5`) |
| `dreamEnabled` | Enable the AutoDream idle memory consolidation run (default `true`) |
| `dreamIdleMinutes` | Idle minutes before a dream run may start (default `10`) |
| `localHistoryRedaction` | Redact sensitive values (paths, env, keys) in tool inputs/results and thinking when session history is restored to the local Web UI, in live-streamed run events, and in the persisted session replay file; the browser-side sanitizer follows the same flag (default `true`) |
| `thinking` | Provider thinking configuration: `true` or `{"type":"enabled","budget_tokens":16000}` |
| `executables` | Explicit rust/node/python executable paths and versions (see below) |
| `elevenlabsApiKey` | ElevenLabs speech-to-text API key |

Declared effort levels per provider (verify against the vendor docs when adding a model — the dial is model-specific, not provider-wide):

| Provider / family | `reasoningEfforts` | Default | Wire field |
|---|---|---|---|
| Anthropic Claude (effort-capable) | `low` `medium` `high` `max` (`max` on newest only) | model default | `output_config.effort` |
| OpenAI GPT-5.x / o-series | `none` `minimal` `low` `medium` `high` (`xhigh` on some) | model default | `reasoning_effort` (Chat) / `reasoning.effort` (Responses) |
| DeepSeek V4 / flash (`low`/`high`/`max`; `medium` maps to `high`) | `low` `high` `max` | `high` | both Anthropic- and OpenAI-compatible endpoints |
| GLM 5.x (`/api/anthropic` and `/coding/paas/v4`) | `none` `minimal` `low` `medium` `high` `xhigh` `max` | `max` | `output_config.effort` / `reasoning_effort` |
| Moonshot Kimi K3.x | `low` `high` `max` | `max` | `output_config.effort` / `reasoning_effort` |
| Gemini 3 Pro (`minimal` `low` `medium` `high`; Flash has no `high` in some tiers) | `minimal` `low` `medium` `high` | model default | `generationConfig.thinkingConfig.thinkingLevel` |

### Configuration loading (priority low → high)

```
1. Built-in defaults
2. ~/.nonoclaw/settings.json                              (user)
3. <cwd>/.nonoclaw/settings.json                          (project)
4. <cwd>/.nonoclaw/settings.local.json                    (gitignored)
5. --settings <path>                                      (explicit file)
6. <cwd>/.nonoclaw/mcp.json                               (standalone MCP)
7. --mcp-config <path>                                    (explicit MCP)
8. Environment variables                                  (process env > file env)
9. CLI flags / Web requests                               (per-run highest)
```

**Merge rules**: scalars overwrite higher-priority; `permissions.allow`/`deny` merge+dedupe across layers; `models[]` is replaced wholesale; `mcpServers` merges by name; `hooks` deep-merges; `env` merges by key (process values win).

### Executable overrides

Explicitly set paths when system PATH versions don't match requirements:

```json
{
  "executables": {
    "rust": {
      "rustc": { "path": "/usr/local/bin/rustc", "version": "1.85.0" },
      "cargo": { "path": "/usr/local/bin/cargo" }
    },
    "node": { "node": { "path": "/opt/node/bin/node" } },
    "python": { "python": { "path": "/usr/bin/python3" }, "requireVirtualEnv": true }
  }
}
```

---

## REST API

NonoClaw exposes HTTP endpoints for external system integration (CI/CD, webhooks, external approval UIs). All endpoints are served on the same `--serve-http` address.

### Run Management

State-changing/control endpoints require authentication. Browser requests use the local HttpOnly ticket established by the UI; automation should send `Authorization: Bearer $NONOCLAW_TOKEN` (or a `?token=` query parameter).

| Method | Path | Description |
|---|---|---|
| `POST` | `/api/run` | Start a headless run with a required `prompt`; optional fields are `session_id`, `model`, `max_turns`, `append_system_prompt`, `arguments`, and `permission_mode`. Returns newline-delimited JSON. |
| `POST` | `/api/sessions/:session_id/cancel` | Request cancellation of that session's active run. |

**Example** — start a run via REST:
```bash
curl -N http://127.0.0.1:8765/api/run \
  -H "Authorization: Bearer $NONOCLAW_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"prompt":"explain Rust ownership","model":"deepseek-v4-pro","max_turns":20,"permission_mode":"auto"}'
```

The response uses `Content-Type: application/x-ndjson`. Each line is one complete JSON object: an `event` envelope followed by a terminal `done` or `error` object.

### Permission Management

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/sessions/:id/permissions` | List pending permission requests (`request_id`, tool name, input, message). |
| `POST` | `/api/sessions/:id/permissions/:request_id` | Approve or deny a pending request. Body: `{"decision":"allow"}` or `{"decision":"deny"}`. |

Enables CI/CD pipelines and webhooks to manage agent permissions without an active WebSocket connection. These endpoints use the same local-ticket/Bearer/query-token authentication policy.

**Example** — approve a pending permission:
```bash
curl -X POST http://127.0.0.1:8765/api/sessions/$SESSION_ID/permissions/$REQUEST_ID \
  -H "Authorization: Bearer $NONOCLAW_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"decision":"allow"}'
```

### Session Info

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/sessions/:id` | Session metadata (model, turn count, token usage, status). |
| `GET` | `/api/sessions/:id/trace` | Redacted technical trace export (safe to share). |

---

## CLI Reference

`nonoclaw --help` is authoritative. Insight → CLI Reference consumes the same Clap definition, groups common options by scenario, exposes defaults/possible values/repeatability/delimiters, and keeps integrations, diagnostics, and runtime environment variables in a collapsed **Advanced** area.

Only one operating mode may be selected per invocation: `--plugin-add`, `--remote`, `--mcp-serve`, `--mcp-serve-memory`, `--list-sessions`, `--serve`, `--acp`, or `--serve-http`. `--public-url` and `--tunnel` require `--serve-http`; `--resume`, `--continue`, `--list-sessions`, and `--no-session` are mutually exclusive.

### Command cookbook

```bash
# Positional prompt, stdin, and machine-readable output
nonoclaw "summarize README.md"
printf '%s\n' "review this workspace" | nonoclaw -p --output-format json

# Safer automation: read-only planning plus an explicit tool allowlist
nonoclaw --permission-mode plan --allowed-tools Read,Grep,Glob "audit this repository"
nonoclaw --permission-mode sandbox-read-only "inspect without writing"
# Fully unattended execution bypasses prompts; use only in an isolated trusted workspace
nonoclaw --dangerously-skip-permissions "apply the approved migration"

# Sessions
nonoclaw --list-sessions
nonoclaw --continue "keep going"
nonoclaw --resume SESSION_ID "resume this task"
nonoclaw --no-session "one-off question"

# Settings and model selection
nonoclaw --settings /path/to/settings.json --model MODEL_ID "review src"

# Web UI: local-only, LAN/token mode, or Cloudflare tunnel
nonoclaw --serve-http 127.0.0.1:8765 --model MODEL_ID
nonoclaw --serve-http 0.0.0.0:8765 --public-url http://LAN_IP:8765
nonoclaw --serve-http 127.0.0.1:8765 --tunnel

# ACP, MCP client/server, and memory-only MCP server
nonoclaw --acp
nonoclaw --mcp-config /path/to/mcp.json "use the configured tool"
nonoclaw --mcp-serve
nonoclaw --mcp-serve-memory

# Remote JSON-lines server and client (run in separate terminals)
nonoclaw --serve 127.0.0.1:8766
nonoclaw --remote 127.0.0.1:8766 "inspect the project"

# Plugins
nonoclaw --plugin-add /absolute/path/to/plugin
nonoclaw --plugin-add https://github.com/example/nonoclaw-plugin.git

# Focused diagnostics
nonoclaw --verbose "diagnose this failure"
RUST_LOG=debug nonoclaw "diagnose this failure"
nonoclaw --tag DIAGNOSTIC_TAG --log-raw-api "capture provider traffic"

# Compaction, limits, and bounded tool concurrency
nonoclaw --context-window 200000 --compact-threshold 150000 "long task"
nonoclaw --no-auto-compact --max-turns 40 --max-tokens 4096 "bounded task"
NONOCLAW_MAX_TOOL_CONCURRENCY=4 nonoclaw "run independent checks"
```

`--log-raw-api` is a sensitive diagnostics channel: files under `.nonoclaw/logs/api/` contain complete unredacted request bodies and raw provider responses. Authorization headers/API keys are excluded, but prompts, tool data, and model output are not. The remote JSON-lines transport has no Web-token layer, so bind `--serve` to loopback or a trusted network.

### Flags checked against `rust/crates/cli/src/main.rs`

| Argument | Default | Purpose |
|---|---|---|
| `[PROMPT]...` | stdin when omitted | Primary prompt; multiple words are joined |
| `-p`, `--print` | false | Explicit headless compatibility marker; local prompt/stdin runs are already headless |
| `--tag TAG` | unset | Tag a created session; tagged sessions are skipped by auto-resume and dream outcome scanning |
| `--model ID` | configured model | Override the conversation model |
| `--permission-mode MODE` | `default` | Eight canonical values: `default`, `accept-edits`, `auto`, `sandbox-workspace-write`, `sandbox-read-only`, `sandbox-strict`, `bypass-permissions`, `plan`; legacy camelCase aliases remain accepted |
| `--allowed-tools LIST` / `--disallowed-tools LIST` | unset | Comma-separated tool filters |
| `--max-turns N` / `--max-tokens N` | resolved config | Bound loop turns and output tokens |
| `--effort LEVEL` | model default | Reasoning effort for the selected model; must be one of its `reasoningEfforts` (otherwise a warning and the model default) |
| `--append-system-prompt TXT` | unset | Append system instructions |
| `--add-dir PATH` | unset | Add a repeatable `NONOCLAW.md` discovery directory |
| `--dangerously-skip-permissions` | false | Bypass permission prompts; conflicts with explicit `--permission-mode` |
| `--output-format text\|json` | `text` | Select human- or machine-readable output |
| `--mcp-config PATH` | unset | Merge MCP client configuration |
| `--resume ID` / `--continue` / `--list-sessions` | unset | Resume one, resume latest, or list sessions; cannot be combined |
| `--no-session` | false | Disable persistence; conflicts with resume/continue/list |
| `--no-auto-compact` | false | Disable automatic transcript compaction |
| `--log-raw-api` | false | Write full unredacted provider request/response traffic for diagnostics |
| `--compact-threshold N` / `--context-window N` | resolved config | Configure compaction threshold/context budget |
| `--settings PATH` | unset | Use an explicit highest-priority settings file after CLI flags |
| `--serve ADDR` / `--remote ADDR` | unset | Run/connect to the remote JSON-lines service |
| `--serve-http ADDR` | unset | Run the HTTP + WebSocket UI |
| `--public-url URL` / `--tunnel` | unset / false | Advertise a LAN URL or start `cloudflared`; each requires `--serve-http` and enables Web token auth |
| `--mcp-serve` | false | Expose built-in tools as an MCP stdio server |
| `--mcp-serve-memory` | false | Expose only Mneme facts/beads/wiki/goals as an MCP stdio server |
| `--acp` | false | Run an ACP stdio server for Zed and other ACP clients |
| `--plugin-add SOURCE` | unset | Install a local-directory or Git-URL plugin and exit |
| `--verbose` | false | Enable focused debug logging (`RUST_LOG` is also supported) |

---

## Architecture

NonoClaw keeps five Rust crates and a React frontend, with one canonical owner per concern:

| Concern | Canonical owner |
|---|---|
| Domain messages, permissions, usage, extension/run events | `nonoclaw-core` |
| Anthropic/OpenAI adapters, retry/capabilities, client construction | `nonoclaw-api` (`ClientFactory`) |
| Tool registry/execution, permissions, tasks, background jobs, MCP | `nonoclaw-tools` (`ToolExecutor`, shared `TaskStore`) |
| Agent loop, runs/cancellation, sessions, config, hooks/skills/profiles, trace | `nonoclaw-engine` (`RunController`, `SessionService`, `ResolvedConfig`) |
| CLI/headless/remote/MCP shell and decomposed HTTP/WS services | `nonoclaw` binary |
| Revisioned client state, technical trace, project UI, media, breath controller | `frontend` |

```text
rust/crates/cli/src/serve_http/
├── protocol.rs         wire tags, envelopes, safe serialization
├── connection.rs       WebSocket lifecycle and dispatch
├── run_handler.rs      run construction/cancel/compact
├── run_api.rs          REST API: POST /api/run (SSE), POST /api/sessions/:id/cancel
├── permission_api.rs   REST API: GET/POST /api/sessions/:id/permissions
├── dream.rs            AutoDream idle scheduler + headless dream runs (v0.19)
├── session_hub.rs      revisioned peer/session synchronization
├── project_service.rs  file tree, Git, ProjectInfo
├── upload_service.rs   bounded attachment processing
├── speech_service.rs   speech-to-text adapter
└── static_service.rs   SPA/PWA assets
```

Compatibility remains part of the architecture: existing CLI flags, tool names/schemas, HTTP routes, WebSocket tags, JSONL sessions, `.nonoclaw` paths, hooks, skills, profiles, plugins, MCP, themes, media, and remote/headless modes are retained and contract-tested.
---

## Environment Variables

| Variable | Description |
|---|---|
| `ANTHROPIC_API_KEY` | API key |
| `ANTHROPIC_BASE_URL` | Custom API endpoint |
| `ANTHROPIC_AUTH_TOKEN` | Bearer auth (alternative) |
| `NONOCLAW_HOME` | Override runtime settings, sessions, memory, skills, and plugins root (default `~/.nonoclaw`) |
| `NONOCLAW_BIN_DIR` | `install.sh` executable destination (default `~/.local/bin`) |
| `NONOCLAW_DATA_DIR` | `install.sh` Web asset root and runtime lookup root (`frontend/dist` is appended) |
| `XDG_DATA_HOME` | Standard data root; used as `$XDG_DATA_HOME/nonoclaw` when `NONOCLAW_DATA_DIR` is unset |
| `SERPER_API_KEY` / `BRAVE_API_KEY` / `DEEPSEEK_API_KEY` | WebSearch backends (checked in that order) |
| `WEBSEARCH_BACKEND` | Force a WebSearch backend (`serper` / `brave` / `deepseek`) when several keys are configured; errors instead of falling back if its key is missing |
| `NONOCLAW_MAX_TOOL_CONCURRENCY` | Maximum parallel tool executions (default `10`; invalid values fall back) |
| `NONOCLAW_SUBAGENT_MAX_TURNS` | Child-agent turn cap (default `24`, hard maximum `200`, never above the parent limit) |
| `NONOCLAW_RAW_API_LOG` | Set to `1`, `true`, or `yes` to enable full unredacted request/raw-SSE logging (same channel as `--log-raw-api`) |
| `NONOCLAW_RAW_API_LOG_MAX_BYTES` | Maximum raw-log content returned by the Web diagnostics endpoint (default `8 MiB`, hard cap `64 MiB`) |
| `NONOCLAW_RAW_API_LOG_RETENTION_DAYS` | Prune raw API log files after this many days (default `7`; `0` disables pruning) |
| `NONOCLAW_ALLOW_INSECURE_HTTP` | If set, allow non-loopback plaintext provider URLs; API keys and prompts then travel without transport encryption |
| `RUST_LOG` | Tracing filter, for example `nonoclaw=debug,hyper=warn` |

---

# 中文版（完整翻译）

NonoClaw 是 [Claude Code](https://claude.ai/code)（Anthropic 的智能体 CLI）的 **Rust 重写版本**。完整的智能体循环、工具调度、权限系统、会话持久化、MCP 客户端/服务端、带 PWA 的 **Web 界面**以及手机与桌面端会话同步。配备增强型系统提示词、手术级编辑规则和反过度工程模式。

> **版本**: v0.5.0 | **目标**: 一个原生 CLI 编程智能体，具备 Apple 风格 UI、语音输入、ECharts/SVG/Mermaid 图表渲染、跨会话记忆、多模态文档理解、**声明式 agent graph**（可复用 DAG 管线，支持路由/看门/断点续跑）、**技能渐进式披露**、**MCP 会话级工具选择**、**精确 BPE 分词**、**本地向量搜索**、**缓存命中率可视化**、**高保真 DOCX/PDF 导出**、**AutoDream 后台记忆整理**和**对抗性验证 agent**。

NonoClaw 0.5.0 在 Linux 上默认使用 QEMU + KVM。每个项目保留独立、持久的虚拟机磁盘。隔离模式下文件与命令工具在 VM 内运行，桌面文件自动与宿主机同步，冲突时先备份再以宿主机内容为准。VM Screen Viewer 可查看完整桌面。旧 Firecracker 磁盘首次启动时自动迁移并创建冷备份，新虚拟机启动失败时自动恢复。应用版本号位于右上角“更多”菜单。

---

## 目录
- [快速开始](#quick-start)
- [功能特性](#features)
- [多模型与多供应商](#multi-model--multi-provider)
- [跨会话记忆 (Mneme)](#cross-session-memory-mneme)
- [LLM Wiki](#llm-wiki-structured-knowledge-compilation)
- [平台差异](#平台差异-linux-macos-windows)
- [权限模式](#permission-modes)
- [Web 界面](#web-ui)
- [移动端与远程访问](#mobile--remote-access)
- [技能与插件](#skills--plugins)
- [Agent 配置文件](#agent-profiles)
- [Agent 图](#agent-graphs)
- [提示词模板](#prompt-templates)
- [项目上下文文件](#project-context-files)
- [配置 (settings.json)](#configuration-settingsjson)
- [REST API](#rest-api)
- [CLI 参考](#cli-reference)
- [架构](#architecture)

---

## 快速开始

### 环境要求与安装路径

- Rust 1.82+（`cargo`）、Node.js 22.12+ 和 npm。安装器会检查这些命令，要求仓库中已提交的 `package-lock.json`，使用 `npm ci`，并以 `--locked` 构建 `nonoclaw` package。
- Anthropic API Key，或已配置的兼容端点（DeepSeek、GLM 等）。
- 可选：Grep 工具所需的 `ripgrep`；`--tunnel` 所需的 `cloudflared`（[安装指南](https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/downloads/)）。

```bash
# Linux/macOS：进入已克隆或已更新仓库后安装
cd rust
bash install.sh

# 默认位置：
#   可执行文件：~/.local/bin/nonoclaw
#   Web 资源：${XDG_DATA_HOME:-$HOME/.local/share}/nonoclaw/frontend/dist

# 升级/重装：更新源码后重复运行同一安装器
git pull --ff-only
bash install.sh

# 自定义目录（支持空格）。若使用非 XDG 的自定义数据目录，运行时也要保留该变量。
NONOCLAW_BIN_DIR="$HOME/我的应用/bin" \
NONOCLAW_DATA_DIR="$HOME/我的应用/share/nonoclaw" \
bash install.sh
export PATH="$HOME/我的应用/bin:$PATH"
export NONOCLAW_DATA_DIR="$HOME/我的应用/share/nonoclaw"

# 或选择标准 XDG 数据根目录
XDG_DATA_HOME="$HOME/.local/share" bash install.sh

# Windows（独立安装器，细节可能与 install.sh 不同）
powershell -ExecutionPolicy Bypass -File install.ps1
```

默认安装 CLI、Web 和 Linux 桌面端。只需 CLI 和 Web 时加 `--no-electron`。安装开始时会显示构建日志路径，失败时会显示该步骤最后 30 行。加 `--verbose` 可实时查看完整构建输出。

安装器复制 release 二进制，不链接 Cargo target；它在目标目录中暂存二进制后原子替换，并验证已安装的可执行文件与 `frontend/dist/index.html`。重复运行会安全替换之前的安装。`NONOCLAW_HOME` 控制运行时设置与 sessions（默认 `~/.nonoclaw`），不等同于 Web 静态资源安装目录。

Linux x64 桌面安装会复用内容相同且权限正确的 Chromium 沙箱。首次配置或文件变化时，脚本会校验 SHA-256，再通过 sudo 和系统 Python 3 设置 root 所有权及 4755 权限。升级 Electron 时需核对 `rust/install.sh` 中的校验值。取消授权仍可使用 CLI 和 Web。

Linux 主显卡为 Intel 且未检测到 iHD 或 i965 驱动时，桌面版会自动使用软件视频解码，保留 GPU 界面合成。安装对应驱动后重启即可重新检测。

### 首次运行与 Web 安全边界

```bash
# 仅本机：loopback 保持低摩擦，无需 token
nonoclaw --serve-http 127.0.0.1:8765 --model MODEL_ID

# Headless
nonoclaw -p "解释 Rust 所有权机制"
```

绑定非 loopback 地址、设置 `--public-url` 或启用 `--tunnel` 后，WebSocket 会强制 token 鉴权。LAN/公网访问应使用桌面 Web UI 生成的含 token 二维码 URL，不要发布或记录该 token。

```bash
# 局域网：监听所有网卡并声明实际 LAN 地址
nonoclaw --serve-http 0.0.0.0:8765 --public-url http://192.168.1.42:8765
```

---

## 功能特性

| 类别 | 详情 |
|---|---|
| **智能体循环** | 流式 SSE、自动重试、多轮 tool-use/tool-result 配对、**孤立修复**（自动修复断裂的 tool_use/tool_result 对）、**thinking 块过滤**（Bedrock 代理兼容）、**分批并行工具执行**（并发上限=10） |
| **跨会话记忆 (Mneme)** | 三层架构：**Facts**（`memory/facts/*.md` 中的不可变知识）、**Beads**（`memory/beads/*.md` 中的任务连续性）、**Transcript**（每次会话的 JSONL 记录）。**混合搜索**（BM25 + 本地向量存储：字符三元组特征哈希嵌入 + 余弦相似度），重要性排序。**独立记忆预算分区**（beads/facts/wiki/index 各有独立 token 上限）。**会话向量索引（Layer 3）**：全会话记录向量化（i8 量化、按文件指纹增量），经 `Memory session_search` 实现跨会话回忆。`Memory` 属于注册表生成的核心工具集合，每次会话自动注入 SystemBlock #2。Git 友好的 Markdown 文件。 |
| **AutoDream** | **闲置后台记忆整理**（v0.19）：用户闲置（默认 ≥10 分钟）、无运行中任务/待审批、且有新会话素材时，服务器自动发起 headless "dream" run——检索近期会话（`session_search`）、关联分析、把可复用知识萃取进 `memory/facts/`，并刷新会话向量索引——记忆从被动记录升级为主动整理。配置：`dreamEnabled`（默认 `true`）/ `dreamIdleMinutes`（默认 `10`）。 |
| **LLM Wiki** | Karpathy 风格的结构化知识编译：`wiki/` 目录含有 concepts、entities、comparisons、decisions、sources 页面。`raw/` 存放不可变的源文档。LLM 充当编译器——摄入原始资料，创建/更新互链的 wiki 页面。BM25 搜索 + `Memory` 工具操作（`wiki_search`、`wiki_ingest`、`wiki_lint`）。`wiki/index.md` 在会话启动时自动注入。 |
| **系统提示词** | 增强型：手术级编辑规则、6 种命名失败模式、反过度工程规则、ToolSearch 使用指南、**Git 上下文在非缓存块中**（缓存跨轮次保持有效）、**记忆回写指令** |
| **子委托与编排** | `Agent` 工具生成完整子代理（自主、depth=1、非交互）；`Coordinator` 并行扇出多任务。全部继承 CancellationToken + hooks + 事件。子级工具集排除 Agent/Coordinator/Graph（禁止递归）。**Graph 工具**执行声明式 DAG 管线。 |
| **Agent 图** | **声明式 DAG 管线**（`.nonoclaw/graphs/<name>.md`）：YAML frontmatter 定义节点（子代理 / LLM 路由 / 人工审批）和 `next` 边；fan-out 并行 + fan-in 汇聚；路由动态选择分支；看门暂停等待人工审批；**checkpoint 断点续跑**。`Graph` 工具动态调用 + `/graph` 斜杠命令。覆盖 Anthropic 全部 5 种工作流模式。 |
| **Agent 配置文件** | `.nonoclaw/agents/*.md` — 可插拔的 agent 角色，自定义系统提示词、工具白名单/黑名单和权限模式。通过 `models[]` 中的 `profile` 字段引用。灵感来源于 Grok Build。内置 **verifier profile**（v0.19）：对抗性验证 agent——任务不是确认实现能工作，而是想方设法搞崩它；所有结论必须有实际执行的命令输出（禁止读码写 PASS）、攻击向量清单（边界/并发/幂等/孤儿操作）、禁用写工具、结构化 VERDICT（PASS/FAIL/INCONCLUSIVE）。 |
| **沙箱与 ACP** | **Landlock 沙箱**（v0.19）：Linux LSM 为 Bash 提供兜底限制（workspace-write / read-only / strict 模式；read-only 与 strict 在 Linux 5.19+ 上同时阻断子进程 TCP），内核探测 + 不支持时优雅回退。**ACP 服务端**（v0.19）：Agent Client Protocol over stdio（`initialize`/`session`/`new`/`prompt`/`cancel`）——Zed 等 ACP 客户端可直接驱动 NonoClaw。 |
| **文件附件** | 通过纸夹按钮、拖拽或粘贴上传 PDF/DOCX/DOC/TXT/MD/PNG/JPG；通过可配置的 Mistral/DeepSeek 文档模型**自动 OCR**；**直接文本提取**（pdftotext + ZIP XML）尽可能跳过 OCR；**嵌入图片提取**（pdfimages + word/media）并为每张图片生成 OCR 描述；多模态模型的 **ContentBlock::Image 注入** |
| **Bash 后台任务** | `run_in_background: true` 启动分离进程，输出持久化到磁盘，完成时注入 `<task_notification>` |
| **MCP** | 客户端（`--mcp-config`）+ 服务端（`--mcp-serve`），**MCP prompts → skill 桥接**，**会话级关键词选择**（每会话仅展示相关 MCP 工具子集，使 tools 数组缓存稳定；`autoSelectMcp`/`autoSelectMcpTopK`） |
| **统一模型配置** | 所有模型集中在单一 `models[]` 数组，通过 `role` 标签（`main`/`doc`/`compact`）区分；`docModel` 和 `compactModel` 通过名称引用；**每模型专属 contextWindow / maxTokens / charsPerToken**；**compactModel** 独立的摘要压缩模型 |
| **多模型切换** | 通过 UI 下拉框或 `/multi` 斜杠命令切换模型；`/multi` 语法错误时显示帮助提示 |
| **权限** | 5 种模式：Default / AcceptEdits / Auto / BypassPermissions / Plan——通过 UI 下拉框切换。**REST API：`GET/POST /api/sessions/:id/permissions`** 用于外部系统异步审批。 |
| **会话** | 按工作目录的 JSONL 持久化，`--resume` / `--continue` / `--list-sessions`，**会话命名**，渐进式元数据 |
| **上下文** | **Segments 压缩**（保留最近 3 轮完整对话）、**two-pass 预压缩**（达 80% 阈值时后台异步压缩）、**microCompact**（v0.19：缓存感知的旧工具结果激进裁剪——2K 阈值、保头尾、最近 8 条消息字节级不动；推迟 autoCompact 且不破坏滚动缓存断点）、可配置 `contextWindow`、**Prompt Cache**（带**缓存稳定前缀** + **滚动 `cache_control` 断点**（v0.19：末消息标记、4 断点上限、tool 块直接标记——Anthropic 兼容供应商高缓存命中率）：技能正文按需经 `Skill` 工具加载；MCP 子集按会话固定）、**精确 BPE 分词**（内置 `tiktoken`，支持 OpenAI/DeepSeek/Qwen/Kimi/GLM/Mistral/MiniMax；Claude 使用启发式回退）、**独立记忆预算分区**（beads/facts/wiki/index） |
| **Token 效率** | **精确 BPE 分词器**（`tiktoken` 3.8.3，纯 Rust 实现且内置 rank 表——无需运行时下载）；**缓存命中率追踪**（DeepSeek `prompt_cache_hit_tokens` + 标准 `cached_tokens`）；**Insight 栏缓存命中率可视化**（分段进度条 + 百分比）；**`extra_body` 字段**用于供应商特定缓存提示（仅 OpenAI 载荷） |
| **目标追踪** | `memory/goals/*.md` 中的多步骤任务计划。Agent 自主管理步骤、验证标准和进度。`Memory goal_create/goal_update/goal_list` 操作。 |
| **技能** | `/skill-name` 注入，**12 个内置技能**，通过路径/触发器/文件发现**动态激活**，参数替换，fork 上下文，使用追踪，热重载，**渐进式披露**（缓存系统前缀仅放元数据；完整正文按需经 `Skill` 工具加载） |
| **插件** | `--plugin-add`，通过 `.nonoclaw/hooks.json` 配置钩子（**shell + prompt + HTTP**，12 种事件类型） |
| **任务系统** | 文件持久化任务存储，依赖图，owner 分配，状态生命周期 |
| **Web 界面** | 生物发光暗色主题，呼吸式 aurora 背景，文件树，Git 面板，Insight 手风琴，Markdown+KaTeX，**工具卡片自动折叠 + 命令预览**，**附件 chips 上传状态**，**"Nono" 助手标签** |
| **PWA** | 添加到主屏幕，离线 SW 缓存，可在 Android/iOS 上安装 |
| **手机同步** | 二维码 → 共享 session → 带 revision 的 `MessagesLoaded` 快照与有序运行事件；客户端拒绝旧连接代次/旧 revision，并在 Run/Clear/完成后同步 peer。 |
| **隧道** | `--tunnel` 自动启动 Cloudflare Tunnel，实现公网 HTTPS 访问；已连接的 Web UI 提供移动端认证 URL 和二维码 |
| **LSP 代码智能** | goToDefinition、findReferences、documentSymbol、workspaceSymbol，基于 ripgrep。无需安装语言服务器。 |
| **导出** | 助手回复支持复制 Markdown 与下载 `.md`，并支持**高保真 DOCX/PDF 导出**（分页画布渲染） |

## 技术透明与呼吸体验

NonoClaw 只展示可验证的运行事实，不展示隐藏思维链。统一 `RunEvent` 同时驱动 CLI、WebSocket、脱敏 trace、Technical Trace 面板和 BreathController，可查看请求/实际模型、上下文、工具校验与权限、Hook、重试、压缩、子 Agent、usage、恢复和唯一终态。Prompt 正文、密钥、Authorization、附件正文和超大工具结果不会进入浏览器状态。

BreathController 将连接与运行事件映射为 idle、connecting、thinking、streaming、tool、waiting、compacting、subagent、success、error、reconnecting；使用连续插值和节流 token 能量，页面隐藏时暂停，并支持 `prefers-reduced-motion` 与文本状态。

安全边界明确：公网/tunnel 访问强制移动 token，localhost 保持低摩擦；完整 provider 流量日志默认关闭。启用 `--log-raw-api` 或 `NONOCLAW_RAW_API_LOG=1` 后，`.nonoclaw/logs/api/` 会写入完整、**未脱敏**的请求正文、raw SSE 响应和 usage；Authorization headers/API keys 不写入，但 prompts 与 provider payload 仍是敏感数据。

Insight 的工具、CLI 与顶层配置参考分别来自 `ToolRegistry`、Clap `Cli` 定义和 `ResolvedConfig` 共享元数据。CLI Reference 同步展示位置 prompt、默认/可选值、重复/分隔语义与安全提示；高频场景按组展示，协议集成、诊断项和运行时环境变量折叠在 Advanced 中。

---

## 多模型与多供应商

所有模型集中在单一 `models[]` 数组中，通过 `role` 标签区分——对话模型、文档处理模型和压缩模型：

```json
{
  "models": [
    {
      "name": "deepseek-v4-pro",
      "label": "DeepSeek V4",
      "baseUrl": "https://api.deepseek.com/anthropic",
      "apiKey": "sk-xxxx",
      "role": ["main"],
      "default": true,
      "contextWindow": 1048576,
      "maxTokens": 8192,
      "charsPerToken": 3,
      "reasoningEfforts": ["low", "high", "max"]
    },
    {
      "name": "claude-sonnet-4-5-20250929",
      "label": "Claude Sonnet 4.5",
      "baseUrl": "https://api.anthropic.com",
      "apiKey": "sk-ant-zzzz",
      "role": ["main", "compact"],
      "contextWindow": 200000,
      "maxTokens": 8192,
      "charsPerToken": 4,
      "reasoningEfforts": ["low", "medium", "high", "max"]
    },
    {
      "name": "mistral-ocr-latest",
      "label": "Mistral OCR",
      "baseUrl": "https://api.mistral.ai",
      "apiKey": "sk-mistral-xxxx",
      "role": ["doc"]
    }
  ],
  "docModel": "mistral-ocr-latest",
  "compactModel": "claude-sonnet-4-5-20250929"
}
```

**模型角色**:
| 角色 | 用途 | UI 下拉框 |
|------|------|:--------:|
| `main`（或空缺） | 对话模型 | 是 |
| `doc` | 文档处理（OCR / 视觉） | 否 |
| `compact` | 摘要 / 压缩 | 否 |

一个模型可以有多个角色——例如 `["main", "compact"]` 表示同一个模型同时用于对话和摘要压缩。

**每模型字段**: `contextWindow`（总 tokens）、`maxTokens`（输出上限）、`charsPerToken`（分词器估算）——覆盖全局默认值。

**运行时切换**: 状态栏的模型名称变为下拉框（需配置 2+ 个 `main` 模型）。切换会为每次运行重建 API `Client`——无需重启。

**`/multi` 斜杠命令**: 用多个模型对比回答：
```
/multi deepseek-v4-pro,glm-5.2 比较 Rust 和 Go 的错误处理机制
```
将提示词依次发送给两个模型，每个回复都标注模型名称。输入错误时显示语法帮助。

### 文档处理（文件附件）

点击纸夹按钮 (📎)、拖拽文件或粘贴上传。支持格式：PDF、DOCX、DOC、TXT、MD、PNG、JPG。

**处理管道**:
```
上传
├─ TXT/MD → 直接读取
├─ PDF    → pdftotext（文字）+ pdfimages（嵌入图片）→ 扫描件则 OCR
├─ DOCX   → ZIP XML <w:t>（文字）+ word/media/（嵌入图片）→ 文字稀少则 OCR
└─ 图片   → DeepSeek OCR 2（切片式）或 Mistral OCR
```

**文档模型提供商**（`provider` 从模型名称自动推断）:
| 提供商 | 模型名称特征 | API 格式 |
|--------|------------|----------|
| `mistral_ocr` | 包含 `mistral` | `POST /v1/ocr` |
| `deepseek_ocr` | 包含 `deepseek`+`ocr` | `POST /v1/chat/completions`（切片式） |
| `generic_vision` | 其他 | `POST /v1/chat/completions` |

嵌入图片会单独 OCR，因此纯文本模型（DeepSeek V4）也能通过内联描述"看到"图片内容。多模态模型（Sonnet）会同时收到 `ContentBlock::Image` 块和 OCR 文本。

---

## 跨会话记忆 (Mneme)

NonoClaw 采用受 [agentmemory](https://github.com/rohitg00/agentmemory) 启发的三层记忆系统。每个会话启动时，前一个会话的知识和任务状态会自动注入到上下文中——不再"从头开始"和重复解释。

### 架构

```
┌──────────────────────────────────────────────────────────┐
│ 第三层：TRANSCRIPT — 每次会话的 JSONL（自动）              │
│   ~/.nonoclaw/projects/<cwd>/sessions/<uuid>.jsonl      │
├──────────────────────────────────────────────────────────┤
│ 第二层：BEADS — 任务连续性（跨会话保持）                   │
│   <cwd>/.nonoclaw/memory/beads/*.md                      │
│   活跃任务、阻塞项、进度跟踪。                              │
├──────────────────────────────────────────────────────────┤
│ 第一层：FACTS — 不可变知识（永久保存）                     │
│   <cwd>/.nonoclaw/memory/facts/*.md                      │
│   约定、偏好、决策、Bug 模式。                             │
└──────────────────────────────────────────────────────────┘
```

### Facts (`memory/facts/*.md`)

每个不可变事实一个 Markdown 文件，带 YAML frontmatter。类型：`preference`、`convention`、`decision`、`architecture`、`bug`。事实**永不删除**——错误的通过 `superseded_by` 标记指向替代者。

```markdown
---
name: pip-use-tsinghua-mirror
title: pip 安装使用清华镜像源
type: preference
importance: 0.9
confidence: 0.95
tags: [python, pip, china]
---

安装 Python 包时始终使用
pip install -i https://mirrors.tuna.tsinghua.edu.cn/pypi/web/simple
```

### Beads (`memory/beads/*.md`)

每个 Bead 追踪一个跨会话的活跃任务。状态：`todo` → `in_progress` → `blocked` → `done`。

```markdown
---
id: bead-abc123
title: 修复生产环境登录超时
status: in_progress
priority: 8
session: abc123
---

## 进展
- [x] 在预发环境复现
- [ ] 根因：连接池耗尽
- [ ] 实现熔断器

## 阻塞项
无。
```

### Memory 工具

| 操作 | 描述 |
|------|------|
| `Memory search <query>` | **混合搜索**（向量余弦 ×2 + BM25 + 重要性排序），查询所有事实 |
| `Memory save` | 创建或更新事实（name、title、type、importance、tags） |
| `Memory forget <name>` | 将事实标记为已取代 |
| `Memory beads` | 列出所有活跃（未完成）的 beads，按优先级排序 |
| `Memory bead_save` | 创建或更新任务 bead |
| `Memory bead_done <id>` | 将 bead 标记为完成 |

模型也可以使用标准的 `Read`/`Write`/`Edit` 工具直接操作 `memory/` 文件。

### 上下文注入

会话启动时，`SystemBlock #2`（非缓存）自动包含：

```
## 活跃任务 (beads)
◌ 修复登录超时 [优先级 8]
  正在调查连接池问题...

## 关键事实
- **pip-use-tsinghua-mirror** (偏好): pip 使用清华源
- **rust-edition-2024** (约定): 新项目使用 Rust 2024
```

活跃 beads（最多 5 个）+ 重要事实（最多 10 个）。总量上限 50KB。

### 示例会话流程

```
会话 1 — 发现
  You:   "pip install 太慢了"
  Nono:  "网络问题。记住用清华源可以吗？"
  You:   "好"
  Nono:  → Memory save: pip-use-tsinghua-mirror.md
         → Memory bead_save: 优化 pip 安装速度

会话 2 — 第二天（自动恢复）
  [系统提示词已包含:]
    ◌ 优化 pip 安装速度 [已完成, 会话 1]
    - pip-use-tsinghua-mirror (偏好)

  You:   "装一个 requests 库"
  Nono:  "pip install -i https://mirrors.tuna.tsinghua.edu.cn/pypi/web/simple requests"
         ↑ 自动用了清华源，不需要你再提醒

会话 3 — 一周后
  You:   "这个项目之前遇到过什么网络问题？"
  Nono:  → Memory search: "network pip mirror"
         返回 pip-use-tsinghua-mirror 事实，告诉你历史上下文
```

---

---

## LLM Wiki（结构化知识编译）

NonoClaw 集成了 Karpathy 的 LLM Wiki 模式——LLM 充当**编译器**，将原始源文档转化为结构化、互链的 Markdown wiki 页面。知识随时间复利增长，而非每次查询都从头检索。

### 架构

```
.nonoclaw/
├── wiki/              ← LLM 维护的结构化知识
│   ├── WIKI.md        ← 编写规范与约定（首先阅读）
│   ├── index.md       ← 所有 wiki 页面的目录
│   ├── log.md         ← 仅追加的摄入日志
│   ├── concepts/      ← "X 是如何工作的？"
│   ├── entities/      ← "X 是什么？"（组件、API、工具）
│   ├── comparisons/   ← "X vs Y？"
│   ├── decisions/     ← "为什么我们选择 X？"
│   └── sources/       ← 每个来源的摘要
└── raw/               ← 不可变源文档（永不修改）
```

### 三种操作

| 操作 | 工具动作 | 描述 |
|------|----------|------|
| **摄入** | `Memory wiki_ingest <路径>` | 读取原始资料，创建/更新 5-15 个 wiki 页面，更新索引和日志 |
| **查询** | `Memory wiki_search <查询>` | 对所有 wiki 页面进行 BM25 搜索，按相关性 × 置信度排序 |
| **检查** | `Memory wiki_lint` | 发现无标签页面、无来源声明、低置信度信息 |

### 为什么用 Wiki 而非 RAG

| RAG | LLM Wiki |
|-----|----------|
| 每次查询重新读取原始文档 | 编译一次，永久查询 |
| 碎片化 chunk，丢失上下文 | 完整页面，人类可读 |
| 无跨文档综合 | 通过 `[[wikilinks]]` 交叉引用 |
| 需要嵌入模型 + 向量数据库 | Markdown + BM25，零依赖 |
| 知识不累积 | 每个新来源受益于所有先前知识 |

灵感来源于 [Andrej Karpathy 的 LLM Wiki 模式](https://github.com/karpathy/llm-wiki)（2026 年 4 月）和 [WikiMind](https://github.com/HAL-9909/llm-wikimind)。

---

## 平台差异（Linux / macOS / Windows）

| 能力 | Linux | macOS | Windows |
|---|---|---|---|
| Bash 工具 shell | `bash`（缺失时回退 `sh`，如 Alpine） | `bash`（回退 `sh`） | `cmd /C` |
| 沙箱（`sandbox-workspace-write` / `sandbox-read-only` / `sandbox-strict`） | Landlock（内核探测 + 优雅回退到常规权限检查；read-only/strict 在 Linux 5.19+ 上阻断子进程 TCP） | Seatbelt（`sandbox-exec`，不可用时回退到常规权限检查） | 不可用；模式回退到常规权限检查 |
| 原始 API 日志查看（`/api/logs/raw`） | 句柄相对 dirfd 后端（`/proc/self/fd`） | 句柄相对 dirfd 后端（`fdopendir` 快照） | 不支持 |
| 原子日志演化（no-clobber / swap） | `renameat2`（`RENAME_NOREPLACE` / `RENAME_EXCHANGE`） | `renameatx_np`（`RENAME_EXCL` / `RENAME_SWAP`） | 不支持 |
| shell profile 隔离 | `--noprofile --norc` | `--noprofile --norc` | 不适用（cmd） |
| 安装器 | `install.sh`（XDG 路径） | `install.sh`（XDG 路径） | 独立安装器；行为可能不同 |

---

## 构建 microVM

可选的 microVM 子系统给 agent 一台一次性 Linux 机器（真实 Chromium + CDP、SSH
shell、共享 `/workspace`）。基础镜像**不随 git 分发**——你需要从 Debian 云镜像一次性
构建它。

前置条件（所有平台）：
1. **docker**——构建镜像和 Linux 运行期 jailer 都用它。
2. 两个大文件放入 `release/vm/`（均不在 git 跟踪内；下载 URL 写在
   `scripts/vm/build-image.sh` 头部）：
   - `debian-12-nocloud.qcow2` —— [Debian 12 nocloud amd64 云镜像](https://cloud.debian.org/images/cloud/bookworm/latest/debian-12-nocloud-amd64.qcow2)
   - `vmlinux-fc.bin` —— Firecracker CI **未压缩 ELF** 内核，例如
     `https://s3.amazonaws.com/spec.ccfc.min/firecracker-ci/v1.10/x86_64/vmlinux-6.1.102`
     （Debian 的 bzImage **无法**启动——Firecracker 加载器会拒绝）。

构建共享资产：
```bash
bash scripts/vm/build-image.sh
# 产物写入 ~/.nonoclaw/vm/：kernel.img、initrd.img、rootfs-bare.ext4、ssh_key{,.pub}
```
构建全程在特权 docker 容器内进行（loop mount + chroot），因此**只能在 Linux 上跑**。
VM 模式下，桌面端和 Web 后端会自动启动当前项目的虚拟机。切换项目会停止上一个实例，正常退出后端会停止当前实例，项目磁盘保留。
网页交互优先使用 `VmBrowser`，桌面应用使用 `VmDesktop`。Bash 和项目文件工具在虚拟机中执行，失败时不会自动回退到宿主机。QEMU 自动使用隔离目录。

默认后端为 QEMU。Linux 需要安装 `qemu-system-x86_64` 并有权访问 `/dev/kvm`。如需切回 Firecracker，在 `~/.nonoclaw/settings.json` 中设置 `vm.backend` 为 `firecracker`，保留 `vm.workspaceMode=isolated`，再重启虚拟机。双向切换均需 Docker 检查 Firecracker 状态。每次更换后端会在停机后将磁盘和状态备份到 `~/.nonoclaw/projects/<项目>/vm/.backend-backups/<实例名>/<uuid>/`，再用当前磁盘启动，保留切换后的改动。试启动失败时，确认停机后自动恢复上一次磁盘和状态。请为备份和恢复各预留一份磁盘空间。备份会一直保留，需手动清理。

隔离模式下，在当前默认 VM 的 `/workspace/<项目目录名>` 内保存文件。即使关闭查看器，桌面端或 Web 后端仍会定期检查两边的文件。后台连续两次看到相同变更后同步，工具调用和正常退出时也会检查。只同步已保存的普通文件，跳过符号链接、敏感路径、`.git`、`.nonoclaw`、`node_modules`、`target`、`release`、`.cache`、`coverage` 和 `.next`。

VM 工具执行前会先同步项目。只有 VM 改动时，文件仍会回传宿主机。两边改动不一致时，以宿主机为准，包括宿主机已删除的文件。同步前会将现有版本保存到实例目录下的 `conflicts/<编号>/`，其中 `info.json` 记录原路径和版本，`host` 和 `guest` 保存各自的内容。历史冲突和首次接管旧磁盘时仅 VM 中存在的文件也按此规则处理，无需手动合并。备份或同步失败时，工具会停止，避免使用过期文件。

平台差异：

| | 构建镜像 | 运行期后端 | 说明 |
|---|---|---|---|
| **Linux + KVM** | 原生（docker） | **QEMU + KVM** | 可选 Docker 运行 Firecracker |
| **Linux，无 KVM** | 原生（docker） | 不可用 | 需要 KVM |
| **macOS** | 不支持——在 Linux 机器上预构建后，把 `~/.nonoclaw/vm/` 拷过来 | **QEMU**（Hypervisor.framework 加速，用户态网络 + hostfwd；完全无需 root） | 与 Linux 共用同一套 ext4/内核资产 |
| **Windows** | 不支持 | 无（无 VM 后端） | 用 WSL2 当 Linux 目标 |

---

## 权限模式

八种模式都可在 UI 下拉框中动态切换。CLI 展示 canonical kebab-case 值；原有 settings/API 使用的 camelCase 值继续作为兼容别名接受。

| CLI 标准值 | 兼容别名 | 行为 |
|---|---|---|
| `default` | — | 自动允许配置中已放行/只读的操作，其他工具请求审批 |
| `accept-edits` | `acceptEdits` | 自动允许文件编辑；Bash 等其他操作仍可能请求审批 |
| `auto` | — | 自动批准规则引擎/分类器允许的操作 |
| `sandbox-workspace-write` | `sandboxWorkspaceWrite` | 在支持的 Linux 上通过 Landlock 允许工作区内写入；工作区外写入仍需审批 |
| `sandbox-read-only` | `sandboxReadOnly` | 启用只读 Landlock 姿态，拒绝写入。在 Linux 5.19+ 上同时阻断 Bash 子进程的 TCP（bind/connect） |
| `sandbox-strict` | `sandboxStrict` | 最严姿态：Landlock 读被收窄到工作区 + 必要系统路径（`/usr`、`/bin`、`/lib` 等），拒绝写入，并阻断子进程 TCP（Linux 5.19+）。macOS 用对应的 `(deny default)` Seatbelt profile |
| `bypass-permissions` | `bypassPermissions` | 跳过权限提示（`--dangerously-skip-permissions`）；仅用于可信隔离工作区 |
| `plan` | — | 只读规划姿态，写入被硬拒绝 |

```bash
nonoclaw --permission-mode sandbox-read-only "审计这个仓库"
```

`--dangerously-skip-permissions` 与显式 `--permission-mode` 冲突。Landlock 模式依赖内核支持；不可用时降级为常规权限检查。

也可通过 `settings.json` 配置（wire/config 继续使用 camelCase）：
```json
{ "permissions": { "defaultMode": "sandboxWorkspaceWrite" } }
```

**REST API**（v0.10+）：`GET /api/sessions/:id/permissions` 列出待处理权限请求；`POST /api/sessions/:id/permissions/:request_id` 审批或拒绝。支持 CI/CD 流水线和 webhook 在无 WebSocket 连接下管理 Agent 权限。

**REST 运行 API**（v0.18+）：`POST /api/run` 通过 HTTP 启动 headless 运行并返回 SSE 事件流；`POST /api/sessions/:id/cancel` 取消运行。详见 [REST API](#rest-api) 章节。

---

## Web 界面

使用 `--serve-http 127.0.0.1:8765` 启动并打开浏览器。

### 布局（三栏）
```
┌─ 状态栏 ───────────────────────────────────────────────────┐
│ «NonoClaw»  [模型▾] [模式▾]  tokens · session  ◰ 主题 ●   │
├──────┬──────────────────────────────────┬───────────────────┤
│ 文件 │  聊天区 (Markdown + KaTeX)       │ INSIGHT 手风琴
│ 树   │  ─────────────────────           │  ▸ 工具（从注册表派生）
│      │  消息气泡                        │  ▸ MCP 服务器
│──────│  用户/助手/工具卡片              │  ▸ 模型
│ GIT  │                                  │  ▸ 技能
│ 面板 │  ┌─ 输入框 ─── [发送↗] ───┐    │  ▸ 钩子
│      │  └─────────────────────────┘    │  ▸ 斜杠命令
│      │                                  │  ▸ 文档与配置
│      │                                  │  ▸ CLI 参考
│      │                                  │  ▸ 项目信息
└──────┴──────────────────────────────────┴───────────────────┘
```

### 主要 UI 功能
- **呼吸式背景** — aurora 光球随 token 输出速度脉动
- **14 种主题** — Biolume / Amber / Meadow / Crimson / Teal / Gold / Aqua / Scarlet / Ember / Frost / Indigo / Burgundy / Espresso / Navy — 暗色模式自动检测，每主题 aurora 调色板
- **文件树** — 点击文件 → 用系统默认编辑器打开；Shift+点击 → VS Code
- **Git 面板** — 分支、领先/落后、暂存/修改/未追踪计数、最近提交（点击 → `git show` 弹窗）、按作者/主题过滤
- **Insight 手风琴** — 工具（点击 → 展开输入 schema + 提示词预览）、MCP 服务器、模型、技能、钩子、斜杠命令、文档与配置（可点击编辑）、CLI 参考、项目信息
- **Markdown 渲染** — GFM 表格、KaTeX 数学公式（行内 `$...$` 和块 `$$...$$`）、语法高亮
- **复制与导出** — 复制助手回复为 Markdown；下载为 `.md` 文件

### 斜杠命令（在输入框中输入）
| 命令 | 描述 |
|---|---|
| `/clear` | 重置对话（内存 + 磁盘） |
| `/compact` | 压缩长上下文 |
| `/skill-name` | 将技能指令注入系统提示词（可带参数：`/deploy prod main`） |
| `/multi model1,model2 <prompt>` | 用多个模型对比回答 |
| `/graph <name> k=v ...` | 预执行声明式 agent graph 后将结果注入上下文 |
| `/rename <title>` | 设置自定义会话标题 |

---

## 移动端与远程访问

### 二维码 + 会话同步

1. 桌面端：`nonoclaw --serve-http 127.0.0.1:8765` → 点击状态栏 ◰ → 二维码出现
2. 手机扫描二维码（同一局域网或隧道）→ 浏览器打开 `?token=...&session=...`
3. 手机加入桌面端的**同一会话**——共享 `SessionHandle`，实时 `MessagesLoaded` 广播
4. "添加到主屏幕" → 独立 PWA 应用

### Cloudflare Tunnel (`--tunnel`)

```bash
# 一次性：安装 cloudflared
curl -L https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-amd64 -o ~/bin/cloudflared
chmod +x ~/bin/cloudflared

# 启动隧道：
nonoclaw --serve-http 127.0.0.1:8765 --tunnel
```

流程：
1. NonoClaw 自动启动 `cloudflared tunnel --url http://127.0.0.1:8765`
2. 捕获 cloudflared 输出中的 `*.trycloudflare.com` URL
3. 自动设置 `public_url`——已连接的 Web UI 通过 QR 按钮提供隧道认证 URL 和二维码

手机可以从任何网络访问 NonoClaw（4G/5G、不同 WiFi、海外）——无需端口转发，无需公网 IP。

### 会话同步逻辑

```
桌面端连接 → shared_sid = 最近会话 → registry["abc123"]
手机扫码    → shared_sid = URL 中的 "abc123" → registry["abc123"].txs += phone

桌面端发送 Run → 事件仅流式传输到桌面端
               → 完成后：MessagesLoaded 广播到手机
               → 手机 UI 自动更新
```

---

## 技能与插件

### 技能 (`/skill-name`)

创建 `.nonoclaw/skills/<name>/SKILL.md`，带 YAML frontmatter：

```markdown
---
name: deploy
description: 部署项目到生产环境
argument-hint: "<env> <branch>"
arguments: [env, branch]
paths: [deploy/**]
triggers: ["deploy|ship|release"]
when_to_use: 当用户要求部署或发布代码时
allowed-tools: [Bash, Read, Write]
context: fork
---
# 部署
运行 `./deploy.sh --env=$1 --branch=$2`
```

**渐进式披露**：缓存的系统前缀只放技能元数据（名称 + 描述 + `when_to_use`）；完整正文在模型调用 `Skill` 工具时按需加载（或显式 `/技能名` 时立即注入）。这样冷前缀更小，且提示缓存能在多轮和技能激活间保持稳定。12 个内置技能（如 `code-review`、`init`、`security-review`）同样遵循该模式。

#### 支持的 Frontmatter 字段

| 字段 | 描述 |
|---|---|
| `name` | 技能名称（作为 `/name` 使用） |
| `description` | 一行用途描述 |
| `paths` | Glob 模式——匹配文件被读/写/编辑时自动激活技能 |
| `triggers` | 正则模式——用户输入匹配时自动激活技能 |
| `when_to_use` | 注入系统提示词的自然语言使用指南 |
| `allowed-tools` | 限制技能可使用的工具 |
| `argument-hint` | CLI 使用提示（显示在自动补全中） |
| `arguments` | `$1`、`$2` 替换所用的位置参数名称 |
| `version` | 技能版本字符串 |
| `model` | 技能激活时覆盖模型 |
| `disable-model-invocation` | 若为 true，模型不能自动调用——仅限斜杠命令 |
| `user-invocable` | 是否可通过 `/name` 调用（默认：true） |
| `context` | `"fork"` 生成隔离子代理；否则内联 |
| `agent` | `context` 为 `"fork"` 时的代理类型 |
| `effort` | 思考深度（`low`/`medium`/`high`） |
| `shell` | Shell 覆盖（`bash`/`powershell`） |

#### 动态激活（CC 兼容）

技能不仅是静态的 `/name` 命令——它们可以动态激活：

| 机制 | 工作方式 |
|---|---|
| **`paths`** | Read/Write/Edit 操作触及匹配文件后，技能自动激活（gitignore 风格 glob 匹配） |
| **`triggers`** | 用户输入正则匹配 → 在第一轮对话前自动加载技能 |
| **文件发现** | 从操作文件路径向上遍历，在会话中途发现嵌套的 `.nonoclaw/skills/` 目录 |
| **条件技能** | 带有 `paths` 的技能延迟加载，直到匹配文件被触及（减少系统提示词臃肿） |

#### 参数替换
技能正文支持 CC 兼容的变量展开：
- `$1`、`$2` — 从 `/name arg1 arg2` 获取的位置参数
- `$ARGUMENTS` — 原始参数字符串
- `$ARGUMENTS[0]`、`$ARGUMENTS[1]` — 索引访问
- `${NONOCLAW_SKILL_DIR}` — 技能自身目录路径
- `${NONOCLAW_SESSION_ID}` — 当前会话 UUID

#### 内置技能（12 个）
无需磁盘扫描始终可用：`verify`、`simplify`、`debug`、`remember`、`loop`、`update-config`、`keybindings-help`、`claude-api`、`code-review`、`init`、`review`、`security-review`

#### 使用追踪
技能调用记录持久化到 `~/.nonoclaw/skill-usage.json`，7 天半衰期衰减——常用技能在列表中排名更高。

#### 热重载
编辑磁盘上的 `SKILL.md` → 通过 `notify` 文件监视器在 500ms 内反映更改（无需重启）。

### 插件

```bash
nonoclaw --plugin-add /path/to/plugin      # 本地目录
nonoclaw --plugin-add https://github.com/... # Git URL
```
安装到 `~/.nonoclaw/plugins/`。插件贡献的技能自动发现。

### 钩子（`.nonoclaw/hooks.json`）

支持三种钩子类型——**Shell 命令**、**LLM Prompt 评估**和 **HTTP POST**：

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "Bash*", "command": "scripts/guard.sh" }
    ],
    "PostToolUse": [
      { "matcher": "*", "command": "notify-send", "args": ["done"] },
      { "matcher": "Write", "prompt": { "model": "claude-haiku-4-5", "timeout_secs": 30 } },
      { "matcher": "*", "http": { "url": "https://hooks.example.com/cc", "headers": { "X-Token": "${HOOK_TOKEN}" } } }
    ]
  }
}
```

| 钩子类型 | 行为 |
|---|---|
| **Shell**（`command` + `args`） | 执行子进程；`PreToolUse` 非零退出 → 阻止工具调用 |
| **Prompt**（`prompt`） | 用小模型（如 Haiku）结合钩子上下文进行评估，强制 JSON Schema `{ ok, reason? }` |
| **HTTP**（`http`） | 向 URL POST JSON 负载，支持 URL/headers 中的环境变量插值 |

**12 种事件类型**: `PreToolUse`、`PostToolUse`、`PostToolUseFailure`、`Notification`、`UserPromptSubmit`、`SessionStart`、`SessionEnd`、`Stop`、`SubagentStart`、`SubagentStop`、`PreCompact`、`PostCompact`

---

## 配置 (settings.json)

完整示例（`~/.nonoclaw/settings.json`）:

```json
{
  "model": "deepseek-v4-pro",
  "contextWindow": 1048576,
  "maxTokens": 8192,
  "env": {
    "ANTHROPIC_API_KEY": "sk-xxxx",
    "ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic",
    "BRAVE_API_KEY": "your-brave-key"
  },
  "models": [
    {
      "name": "deepseek-v4-pro", "label": "DeepSeek V4",
      "baseUrl": "https://api.deepseek.com/anthropic",
      "apiKey": "sk-xxxx", "default": true
    },
    {
      "name": "glm-5.2", "label": "GLM 5.2",
      "baseUrl": "https://open.bigmodel.cn/api/anthropic",
      "apiKey": "sk-yyyy"
    }
  ],
  "mcpServers": {
    "my-server": { "command": "npx", "args": ["-y", "@scope/mcp-server"] }
  },
  "permissions": {
    "defaultMode": "auto",
    "allow": ["Bash(cargo build:*)"],
    "deny": ["Bash(sudo:*)"]
  },
  "compactThreshold": 80000,
  "autoCompact": true
}
```

### 顶层字段

| 字段 | 描述 |
|---|---|
| `model` | 默认模型（当 `models[]` 不存在时使用） |
| `contextWindow` | 全局上下文窗口（被每模型的 `contextWindow` 覆盖） |
| `maxTokens` | 全局每轮最大输出 tokens（被每模型的 `maxTokens` 覆盖） |
| `charsPerToken` | 全局 chars-per-token 估算器（默认 4；可被每模型覆盖） |
| `env` | 服务端解析的配置输入和 `$ENV` 引用；已有进程值优先，规范解析不会修改进程状态 |
| `models[]` | 所有模型配置：`name`、`label`、`baseUrl`、`apiKey`、`role[]`、`default`、`contextWindow`、`maxTokens`、`charsPerToken` |
| `docModel` | 文档处理（OCR）的模型名称引用 |
| `compactModel` | 自动压缩摘要的模型名称引用 |
| `mcpServers` | MCP 服务器配置：`command`、`args`、`env` |
| `permissions.defaultMode` | `default` / `acceptEdits` / `auto` / `bypassPermissions` / `plan` |
| `permissions.allow` | 始终允许的工具模式 |
| `permissions.deny` | 始终拒绝的工具模式 |
| `compactThreshold` | 自动压缩触发阈值（估算 tokens） |
| `autoCompact` | 启用/禁用自动压缩 |
| `autoSelectMcp` | 将展示的 MCP 工具收窄为关键词相关子集，并按会话固定以保持 tools 数组缓存稳定（默认 `true`） |
| `autoSelectMcpTopK` | 收窄时展示的 MCP 工具数量上限（默认 `5`） |
| `dreamEnabled` | 启用 AutoDream 闲置记忆整理 run（默认 `true`） |
| `dreamIdleMinutes` | 触发 dream run 所需的闲置分钟数（默认 `10`） |

---

## CLI 参考

`nonoclaw --help` 是参数权威来源。Insight → CLI Reference 消费同一份 Clap 定义：主区按场景分组并展示默认值、可选值、重复/分隔语义；协议集成、诊断参数和运行时环境变量收纳在折叠的 **Advanced** 区域。

每次调用只能选择一种运行模式：`--plugin-add`、`--remote`、`--mcp-serve`、`--mcp-serve-memory`、`--list-sessions`、`--serve`、`--acp` 或 `--serve-http`。`--public-url` 与 `--tunnel` 必须配合 `--serve-http`；`--resume`、`--continue`、`--list-sessions`、`--no-session` 互斥。

### 场景命令

```bash
# 位置参数、stdin 与机器可读输出
nonoclaw "总结 README.md"
printf '%s\n' "审查当前工作区" | nonoclaw -p --output-format json

# 安全自动化：只读规划 + 显式工具白名单
nonoclaw --permission-mode plan --allowed-tools Read,Grep,Glob "审计这个仓库"
nonoclaw --permission-mode sandbox-read-only "只检查，不写入"
# 完全无人值守会绕过权限提示；仅在可信且隔离的工作区使用
nonoclaw --dangerously-skip-permissions "执行已批准的迁移"

# Sessions
nonoclaw --list-sessions
nonoclaw --continue "继续"
nonoclaw --resume SESSION_ID "恢复这个任务"
nonoclaw --no-session "一次性问题"

# Settings 与模型
nonoclaw --settings /path/to/settings.json --model MODEL_ID "审查 src"

# Web：仅本机、LAN/token 模式、Cloudflare tunnel
nonoclaw --serve-http 127.0.0.1:8765 --model MODEL_ID
nonoclaw --serve-http 0.0.0.0:8765 --public-url http://LAN_IP:8765
nonoclaw --serve-http 127.0.0.1:8765 --tunnel

# ACP、MCP client/server 与仅记忆 MCP server
nonoclaw --acp
nonoclaw --mcp-config /path/to/mcp.json "调用已配置的工具"
nonoclaw --mcp-serve
nonoclaw --mcp-serve-memory

# Remote JSON-lines server / client（在两个终端分别运行）
nonoclaw --serve 127.0.0.1:8766
nonoclaw --remote 127.0.0.1:8766 "检查项目"

# Plugins
nonoclaw --plugin-add /绝对路径/plugin
nonoclaw --plugin-add https://github.com/example/nonoclaw-plugin.git

# 聚焦诊断
nonoclaw --verbose "诊断这个错误"
RUST_LOG=debug nonoclaw "诊断这个错误"
nonoclaw --tag DIAGNOSTIC_TAG --log-raw-api "捕获 provider 流量"

# 压缩、限制与工具并发
nonoclaw --context-window 200000 --compact-threshold 150000 "长任务"
nonoclaw --no-auto-compact --max-turns 40 --max-tokens 4096 "受限任务"
NONOCLAW_MAX_TOOL_CONCURRENCY=4 nonoclaw "并行运行独立检查"
```

`--log-raw-api` 是敏感诊断通道：`.nonoclaw/logs/api/` 中会保存完整、未脱敏的请求正文和 provider 原始响应。Authorization headers/API keys 不会写入，但 prompts、工具数据与模型输出都不会脱敏。Remote JSON-lines 传输没有 Web token 层，因此 `--serve` 应只绑定 loopback 或可信网络。

### 与 `rust/crates/cli/src/main.rs` 核对的参数

| 参数 | 默认值 | 用途 |
|---|---|---|
| `[PROMPT]...` | 省略时读 stdin | 主提示词；多个词会拼接 |
| `-p`, `--print` | false | 显式 headless 兼容标记；本地 prompt/stdin 原本就是 headless |
| `--tag TAG` | 未设置 | 给新 session 打标签；带标签 session 不参与自动恢复和 dream outcome 扫描 |
| `--model ID` | 配置模型 | 覆盖会话模型 |
| `--permission-mode MODE` | `default` | 八个标准值：`default`、`accept-edits`、`auto`、`sandbox-workspace-write`、`sandbox-read-only`、`sandbox-strict`、`bypass-permissions`、`plan`；兼容旧 camelCase 别名 |
| `--allowed-tools LIST` / `--disallowed-tools LIST` | 未设置 | 逗号分隔的工具过滤器 |
| `--max-turns N` / `--max-tokens N` | 解析后的配置 | 限制循环轮次和输出 tokens |
| `--append-system-prompt TXT` | 未设置 | 追加系统提示词 |
| `--add-dir PATH` | 未设置 | 追加可重复的 `NONOCLAW.md` 搜索目录 |
| `--dangerously-skip-permissions` | false | 绕过权限提示；与显式 `--permission-mode` 冲突 |
| `--output-format text\|json` | `text` | 人类可读或机器可读输出 |
| `--mcp-config PATH` | 未设置 | 合并 MCP client 配置 |
| `--resume ID` / `--continue` / `--list-sessions` | 未设置 | 恢复指定/最近会话或列出会话；不可组合 |
| `--no-session` | false | 本次运行不持久化 session；与恢复/继续/列出互斥 |
| `--no-auto-compact` | false | 禁用自动压缩 |
| `--log-raw-api` | false | 写入完整、未脱敏的 provider 请求/响应诊断日志 |
| `--compact-threshold N` / `--context-window N` | 解析后的配置 | 配置压缩阈值与上下文预算 |
| `--settings PATH` | 未设置 | 使用显式 settings 文件；CLI flags 优先级更高 |
| `--serve ADDR` / `--remote ADDR` | 未设置 | 启动/连接 remote JSON-lines 服务 |
| `--serve-http ADDR` | 未设置 | 启动 HTTP + WebSocket UI |
| `--public-url URL` / `--tunnel` | 未设置 / false | 发布 LAN URL 或启动 `cloudflared`；都要求 `--serve-http` 并启用 Web token 鉴权 |
| `--mcp-serve` | false | 以 MCP stdio server 暴露内建工具 |
| `--mcp-serve-memory` | false | 仅以 MCP stdio server 暴露 Mneme facts/beads/wiki/goals |
| `--acp` | false | 为 Zed 等 ACP client 启动 ACP stdio server |
| `--plugin-add SOURCE` | 未设置 | 安装本地目录或 Git URL plugin 后退出 |
| `--verbose` | false | 开启聚焦 debug 日志；也支持 `RUST_LOG` |

---

## 架构

根 README 是产品与架构的权威说明。���前唯一所有权边界为：`nonoclaw-core` 管领域类型和运行事件；`nonoclaw-api` 管 Provider 与 `ClientFactory`；`nonoclaw-tools` 管注册表、`ToolExecutor`、共享任务状态、后台进程、MCP 和**本地向量存储**（字符三元组特征哈希 + 余弦相似度）；`nonoclaw-engine` 管 `RunController`、`SessionService`、`ResolvedConfig`、扩展运行时与 trace，以及**精确 BPE 分词**（`tiktoken`）；CLI crate 只负责 headless/remote/MCP/Web 适配，其中 `serve_http/` 已按 protocol、connection、run、run_api（REST `/api/run`）、permission_api（REST 权限审批）、session、project、upload、speech、static 拆分；React 前端消费 revision/sequence 协议、Technical Trace、BreathController 与**缓存命中率可视化**。

现有 CLI flags、工具名/schema、HTTP routes、WebSocket tags、JSONL session、`.nonoclaw` 路径、Hooks、Skills、Profiles、Plugins、MCP、三主题、媒体与兼容入口均保留。

---

## 环境变量

| 变量 | 描述 |
|---|---|
| `ANTHROPIC_API_KEY` | API 密钥 |
| `ANTHROPIC_BASE_URL` | 自定义 API 端点 |
| `ANTHROPIC_AUTH_TOKEN` | Bearer 认证（替代方式） |
| `NONOCLAW_HOME` | 覆盖运行时 settings、sessions、memory、skills 与 plugins 根目录（默认 `~/.nonoclaw`） |
| `NONOCLAW_BIN_DIR` | `install.sh` 可执行文件目标目录（默认 `~/.local/bin`） |
| `NONOCLAW_DATA_DIR` | `install.sh` Web 资源根目录及运行时查找根目录（自动追加 `frontend/dist`） |
| `XDG_DATA_HOME` | 标准数据根目录；未设置 `NONOCLAW_DATA_DIR` 时使用 `$XDG_DATA_HOME/nonoclaw` |
| `SERPER_API_KEY` / `BRAVE_API_KEY` / `DEEPSEEK_API_KEY` | WebSearch 后端（按此顺序取第一个已配置的） |
| `WEBSEARCH_BACKEND` | 多个 key 并存时强制指定 WebSearch 后端（`serper` / `brave` / `deepseek`）；对应 key 缺失时报错，不静默回退 |
| `NONOCLAW_MAX_TOOL_CONCURRENCY` | 最大并行工具执行数（默认 `10`；非法值回退默认） |
| `NONOCLAW_SUBAGENT_MAX_TURNS` | 子代理轮次上限（默认 `24`，硬上限 `200`，且不超过父运行限制） |
| `NONOCLAW_RAW_API_LOG` | 设为 `1`、`true` 或 `yes`，开启完整未脱敏请求/raw-SSE 日志（等同 `--log-raw-api` 通道） |
| `NONOCLAW_RAW_API_LOG_MAX_BYTES` | Web 诊断端点返回的 raw log 最大内容量（默认 `8 MiB`，硬上限 `64 MiB`） |
| `NONOCLAW_RAW_API_LOG_RETENTION_DAYS` | raw API 日志保留天数（默认 `7`；`0` 禁止清理） |
| `NONOCLAW_ALLOW_INSECURE_HTTP` | 设置后允许非 loopback 明文 provider URL；API keys 与 prompts 将失去传输加密 |
| `RUST_LOG` | tracing filter，例如 `nonoclaw=debug,hyper=warn` |

## License

MIT
