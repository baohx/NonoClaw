//! Canonical session persistence and resume service.
//!
//! Every persisted session is owned by exactly one writer actor in this
//! process. All transcript and metadata mutations are serialized through that
//! actor so the in-memory revision and JSONL order advance together.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, OnceLock, Weak};

use nonoclaw_core::Message;
use nonoclaw_tools::{RecoveredToolResult, SessionReader};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

/// Tag stamped on background AutoDream consolidation sessions. Lets the UI and
/// `most_recent_session` distinguish machine-generated transcripts from the
/// user's working sessions.
pub const DREAM_SESSION_TAG: &str = "dream";

/// Tag for bench-smoke harness sessions (`nonoclaw --tag bench-smoke`, driven
/// by `bench/terminal-bench/run_local_smoke.py` after every dream). Same
/// exclusion semantics as dream sessions: auto-resume must not land on them.
pub const BENCH_SMOKE_SESSION_TAG: &str = "bench-smoke";

/// One JSONL line in a session file. The wire representation is retained for
/// compatibility with all existing session files.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionEntry {
    Session {
        id: String,
        cwd: String,
        model: String,
        started: String,
    },
    Message(Message),
    Summary {
        text: String,
    },
    CustomTitle {
        title: String,
    },
    AiTitle {
        title: String,
    },
    LastPrompt {
        prompt: String,
    },
    Tag {
        tag: String,
    },
    Mode {
        mode: String,
    },
    /// Append-only marker: every line before it in the file is transcript
    /// superseded by a compaction. Those lines are kept on disk verbatim
    /// (excluded from the live message list) so the original history is
    /// never destroyed. Compaction appends this marker plus the replacement
    /// messages instead of rewriting the file.
    CompactionBoundary {
        /// Session revision at the time compaction replaced the transcript.
        revision: u64,
    },
    /// Versioned, redacted replay facts for one completed root run. Version 1
    /// is the legacy timing-only batch; version 2 keeps the complete low-
    /// frequency root stream plus scoped child lifecycle/tool facts.
    Trace {
        #[serde(default = "legacy_trace_schema_version")]
        schema_version: u16,
        run_id: String,
        events: Vec<nonoclaw_core::run_event::EventEnvelope>,
    },
    /// Outcome metadata for one completed run — the trajectory-level reward
    /// label (Level-1 RL data): terminal status, heuristic reward score,
    /// turn count, and a human-readable finish detail. Appended exactly once
    /// per run, right after the terminal event.
    RunOutcome {
        run_id: String,
        /// "done" | "cancelled" | "error"
        status: String,
        /// Heuristic reward: done=1.0, cancelled=-0.3, error=-1.0,
        /// with reductions for max_turns/budget/context-limit exhaustion.
        reward: f64,
        turns: u32,
        /// Short finish detail (completed message / cancel reason / error kind).
        detail: String,
        /// Wall-clock unix seconds when this outcome was appended. Used by
        /// the dream ledger to distinguish new runs appended to an
        /// already-analyzed session. `default` keeps old JSONL parseable.
        #[serde(default)]
        ts: u64,
        /// Cumulative input tokens for the run (from `FinalResult.usage`).
        /// `default` keeps old JSONL parseable; 0 for cancelled/error runs
        /// which have no result payload.
        #[serde(default)]
        input_tokens: u64,
        /// Cumulative prompt-cache READ hits (Anthropic `cache_read_input_tokens`
        /// / DeepSeek `prompt_cache_hit_tokens`). Raw counts are stored so any
        /// downstream ratio survives schema evolution.
        #[serde(default)]
        cache_read_tokens: u64,
        /// Cumulative prompt-cache WRITES (`cache_creation_input_tokens`).
        #[serde(default)]
        cache_creation_tokens: u64,
        /// Provider wire dialect label ("anthropic" | "openai" |
        /// "responses" | "gemini"). Determines the denominator semantics
        /// for the cache-hit ratio: Anthropic `input_tokens` EXCLUDES the
        /// cache siblings (denominator = input + read + creation), the
        /// OpenAI-style dialects embed cached tokens inside `prompt_tokens`
        /// (denominator = input alone). `default` keeps old JSONL parseable
        /// (legacy rows fall back to the counter-shape heuristic).
        #[serde(default)]
        api_format: String,
    },
    /// Running total of real API token usage (accumulated across all
    /// completed runs). Used to restore the frontend right-rail in/out
    /// display across server restarts.
    CumulativeUsage {
        input_tokens: u64,
        output_tokens: u64,
        cache_creation_input_tokens: u64,
        cache_read_input_tokens: u64,
    },
}

pub use nonoclaw_core::{SessionRepair, SessionRepairKind};

/// A revisioned view of one session. Revisions increase exactly once per
/// successful mutation command, regardless of how many JSONL lines it writes.
#[derive(Debug, Clone)]
pub struct SessionSnapshot {
    pub revision: u64,
    pub started: Option<String>,
    pub summary: String,
    pub messages: Vec<Message>,
    /// Original transcript for display-only consumers. This never replaces
    /// `messages` for model execution.
    pub display_messages: Vec<Message>,
    pub title: Option<String>,
    pub tag: Option<String>,
    pub mode: Option<String>,
    pub repairs: Vec<SessionRepair>,
    /// Cumulative real API token usage from all completed runs, persisted
    /// across server restarts. `None` if no runs have completed yet.
    pub cumulative_usage: Option<CumulativeUsageWire>,
    /// Persisted timing traces (one batch per completed run) for accurate
    /// ledger replay. Empty for legacy sessions recorded before traces
    /// existed; the frontend falls back to message-`ts` inference.
    pub traces: Vec<PersistedTraceWire>,
}

/// Wire-friendly representation of cumulative token usage, used in both
/// SessionSnapshot and the WS `messages_loaded` frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CumulativeUsageWire {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_read_input_tokens: u64,
}

/// Current persisted replay schema. Older trace lines omit the field and are
/// interpreted as version 1 without rewriting their original JSON.
pub const TRACE_SCHEMA_VERSION: u16 = 2;

fn legacy_trace_schema_version() -> u16 {
    1
}

/// One run's versioned replay facts, as sent in `messages_loaded`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedTraceWire {
    #[serde(default = "legacy_trace_schema_version")]
    pub schema_version: u16,
    pub run_id: String,
    pub events: Vec<nonoclaw_core::run_event::EventEnvelope>,
}

/// Metadata for a discovered session (for `--list-sessions`).
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub id: String,
    pub started: Option<String>,
    pub message_count: usize,
    pub summary: String,
    pub title: Option<String>,
    pub tag: Option<String>,
    pub mtime: std::time::SystemTime,
    /// Number of completed runs with a persisted reward label (RunOutcome).
    pub run_outcomes: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("session writer is closed")]
    Closed,
    #[error("session revision conflict: expected {expected}, current {current}")]
    RevisionConflict { expected: u64, current: u64 },
}

pub type SessionResult<T> = std::result::Result<T, SessionError>;

type Reply<T> = oneshot::Sender<SessionResult<T>>;

/// Cross-process exclusion for one JSONL transcript. The in-process writer
/// registry prevents duplicate writers inside one process, while this lock
/// keeps a second server process from appending concurrently and interleaving
/// JSONL records. The PID marker permits recovery after an ungraceful exit.
struct SessionFileLock {
    path: PathBuf,
    token: String,
}

impl SessionFileLock {
    fn acquire(session_path: &Path) -> std::io::Result<Self> {
        let lock_path = session_lock_path(session_path);
        let token = uuid::Uuid::new_v4().to_string();
        let own_writer_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        ensure_session_dirs(&lock_path)?;
        loop {
            let mut options = std::fs::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&lock_path) {
                Ok(mut file) => {
                    let started = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|duration| duration.as_secs())
                        .unwrap_or(0);
                    let result = (|| {
                        writeln!(file, "{} {} {}", std::process::id(), started, token)?;
                        file.sync_all()
                    })();
                    if let Err(error) = result {
                        let _ = std::fs::remove_file(&lock_path);
                        return Err(error);
                    }
                    return Ok(Self {
                        path: lock_path,
                        token,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    // A just-dropped handle in this process may leave its
                    // writer thread a few scheduler ticks away from releasing
                    // the lock. Wait briefly for that graceful shutdown before
                    // reporting contention. A live writer with a retained
                    // handle is returned by the in-process registry earlier.
                    if lock_owner_pid(&lock_path) == Some(std::process::id())
                        && std::time::Instant::now() < own_writer_deadline
                    {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    if lock_is_stale(&lock_path) {
                        match std::fs::remove_file(&lock_path) {
                            Ok(()) => continue,
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                            Err(error) => return Err(error),
                        }
                    }
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        format!(
                            "session {} is already open by another process",
                            session_path.display()
                        ),
                    ));
                }
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for SessionFileLock {
    fn drop(&mut self) {
        let owned = std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|contents| contents.split_whitespace().nth(2).map(str::to_owned))
            .is_some_and(|token| token == self.token);
        if owned {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn session_lock_path(session_path: &Path) -> PathBuf {
    let mut lock = session_path.as_os_str().to_os_string();
    lock.push(".lock");
    PathBuf::from(lock)
}

fn lock_owner_pid(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|contents| parse_lock_pid(&contents))
}

fn parse_lock_pid(contents: &str) -> Option<u32> {
    let first = contents.split_whitespace().next()?;
    first.strip_prefix("pid=").unwrap_or(first).parse().ok()
}

fn lock_is_stale(path: &Path) -> bool {
    const MAX_LOCK_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    let Ok(contents) = std::fs::read_to_string(path) else {
        return std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .and_then(|modified| modified.elapsed().map_err(std::io::Error::other))
            .map(|age| age > MAX_LOCK_AGE)
            .unwrap_or(true);
    };
    let pid = parse_lock_pid(&contents);
    #[cfg(target_os = "linux")]
    if let Some(pid) = pid {
        if !Path::new("/proc").join(pid.to_string()).exists() {
            return true;
        }
        return false;
    }
    let _ = pid;
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .and_then(|modified| modified.elapsed().map_err(std::io::Error::other))
        .map(|age| age > MAX_LOCK_AGE)
        .unwrap_or(true)
}

enum SessionCommand {
    AppendMessage(Message, Reply<u64>),
    ReplaceAfterCompact {
        messages: Vec<Message>,
        expected_revision: u64,
        reply: Reply<u64>,
    },
    Clear(Reply<u64>),
    AppendMetadata(SessionEntry, Reply<u64>),
    Snapshot(Reply<SessionSnapshot>),
    HistoryPage {
        before: usize,
        limit: usize,
        reply: Reply<SessionHistoryPage>,
    },
}

/// One `load_older` page: messages strictly before `before`, ascending,
/// with the session revision for ordering checks.
#[derive(Debug, Clone)]
pub struct SessionHistoryPage {
    pub revision: u64,
    pub messages: Vec<Message>,
    /// Number of messages older than this page (0 = start reached).
    pub remaining: usize,
}

struct SessionInner {
    id: String,
    path: PathBuf,
    tx: mpsc::Sender<SessionCommand>,
}

/// Cloneable command handle for one canonical session writer.
#[derive(Clone)]
pub struct Session {
    inner: Arc<SessionInner>,
}

impl Session {
    pub fn id(&self) -> &str {
        &self.inner.id
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Read the session JSONL directly from disk (bypassing the writer actor)
    /// and return the originally persisted text of the tool result for
    /// `tool_use_id`, with its error flag. `None` when the id is unknown or
    /// the file cannot be read. Used by `RecoverToolResult` to restore
    /// pruned tool results without mutating history or re-executing tools.
    pub fn tool_result(&self, tool_use_id: &str) -> Option<RecoveredToolResult> {
        read_tool_result(self.path(), tool_use_id)
    }

    pub async fn snapshot(&self) -> SessionResult<SessionSnapshot> {
        self.request(SessionCommand::Snapshot).await
    }

    /// Read one page of older messages (strictly before `before`, ascending)
    /// without materializing a full snapshot. Used by UI history paging.
    pub async fn history_page(
        &self,
        before: usize,
        limit: usize,
    ) -> SessionResult<SessionHistoryPage> {
        self.request(|reply| SessionCommand::HistoryPage {
            before,
            limit,
            reply,
        })
        .await
    }

    pub async fn append(&self, message: Message) -> SessionResult<u64> {
        self.request(|reply| SessionCommand::AppendMessage(message, reply))
            .await
    }

    pub async fn replace_after_compact(
        &self,
        messages: Vec<Message>,
        expected_revision: u64,
    ) -> SessionResult<u64> {
        self.request(|reply| SessionCommand::ReplaceAfterCompact {
            messages,
            expected_revision,
            reply,
        })
        .await
    }

    pub async fn clear(&self) -> SessionResult<u64> {
        self.request(SessionCommand::Clear).await
    }

    pub async fn write_custom_title(&self, title: impl Into<String>) -> SessionResult<u64> {
        self.append_metadata(SessionEntry::CustomTitle {
            title: title.into(),
        })
        .await
    }

    pub async fn write_ai_title(&self, title: impl Into<String>) -> SessionResult<u64> {
        self.append_metadata(SessionEntry::AiTitle {
            title: title.into(),
        })
        .await
    }

    pub async fn write_last_prompt(&self, prompt: impl Into<String>) -> SessionResult<u64> {
        self.append_metadata(SessionEntry::LastPrompt {
            prompt: prompt.into(),
        })
        .await
    }

    pub async fn write_tag(&self, tag: impl Into<String>) -> SessionResult<u64> {
        self.append_metadata(SessionEntry::Tag { tag: tag.into() })
            .await
    }

    pub async fn write_mode(&self, mode: impl Into<String>) -> SessionResult<u64> {
        self.append_metadata(SessionEntry::Mode { mode: mode.into() })
            .await
    }

    /// Append a Level-1 RL reward label for one completed run.
    /// `api_format_label` is `ApiFormat::label()` — persisted so offline
    /// consumers (dream cache triage) pick the right denominator semantics;
    /// pass an empty string only in tests that don't care.
    #[allow(clippy::too_many_arguments)]
    pub async fn write_run_outcome(
        &self,
        run_id: &str,
        status: &str,
        reward: f64,
        turns: u32,
        detail: &str,
        usage: &nonoclaw_core::usage::Usage,
        api_format_label: &str,
    ) -> SessionResult<u64> {
        self.append_metadata(SessionEntry::RunOutcome {
            run_id: run_id.to_string(),
            status: status.to_string(),
            reward,
            turns,
            detail: detail.to_string(),
            ts: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            input_tokens: usage.input_tokens,
            cache_read_tokens: usage.cache_read_input_tokens,
            cache_creation_tokens: usage.cache_creation_input_tokens,
            api_format: api_format_label.to_string(),
        })
        .await
    }

    /// Persist one completed root run's complete low-frequency replay facts.
    /// Content deltas are filtered by `TraceCollector`; durable boundaries are
    /// intentionally not count-truncated because replay must remain exact.
    pub async fn write_trace(
        &self,
        run_id: &str,
        events: Vec<nonoclaw_core::run_event::EventEnvelope>,
    ) -> SessionResult<u64> {
        self.append_metadata(SessionEntry::Trace {
            schema_version: TRACE_SCHEMA_VERSION,
            run_id: run_id.to_string(),
            events,
        })
        .await
    }

    pub async fn write_usage(&self, usage: &CumulativeUsageWire) -> SessionResult<u64> {
        self.append_metadata(SessionEntry::CumulativeUsage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
            cache_read_input_tokens: usage.cache_read_input_tokens,
        })
        .await
    }

    pub async fn write_summary(&self, text: impl Into<String>) -> SessionResult<u64> {
        self.append_metadata(SessionEntry::Summary { text: text.into() })
            .await
    }

    async fn append_metadata(&self, entry: SessionEntry) -> SessionResult<u64> {
        self.request(|reply| SessionCommand::AppendMetadata(entry, reply))
            .await
    }

    async fn request<T>(&self, make: impl FnOnce(Reply<T>) -> SessionCommand) -> SessionResult<T> {
        let (reply, receive) = oneshot::channel();
        self.inner
            .tx
            .send(make(reply))
            .map_err(|_| SessionError::Closed)?;
        receive.await.map_err(|_| SessionError::Closed)?
    }
}

/// Canonical owner of session discovery, loading, and actor creation.
///
/// `list_sessions` fingerprints each JSONL by (len, mtime) and reuses the
/// previously parsed `SessionInfo` when the file is untouched, so listing a
/// large project stays cheap. All clones share one process-wide cache cell;
/// writing is always persisted to the JSONL first, the cache may only lag.
#[derive(Debug, Clone, Default)]
pub struct SessionService {
    list_cache: Arc<CacheCell<Mutex<HashMap<PathBuf, ListCache>>>>,
}

/// Per-sessions-dir list cache: file fingerprint → parsed metadata.
type ListCache = HashMap<String, CachedSessionInfo>;

#[derive(Debug, Clone)]
struct CachedSessionInfo {
    len: u64,
    mtime_ms: u64,
    info: SessionInfo,
}

fn writer_registry() -> &'static Mutex<HashMap<PathBuf, Weak<SessionInner>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Weak<SessionInner>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Interior-mutable Default (a `Default` impl that produces an unset cell).
struct CacheCell<T: Default> {
    value: OnceLock<T>,
}

impl<T: Default> std::fmt::Debug for CacheCell<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CacheCell")
    }
}

impl<T: Default> Default for CacheCell<T> {
    fn default() -> Self {
        Self {
            value: OnceLock::new(),
        }
    }
}

impl<T: Default> CacheCell<T> {
    fn get(&self) -> &T {
        self.value.get_or_init(T::default)
    }
}

impl SessionService {
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a fresh lazily-persisted session. The header is written together
    /// with its first command so abandoned sessions leave no empty files.
    pub fn create(
        &self,
        cwd: &Path,
        id: impl Into<String>,
        model: impl Into<String>,
    ) -> SessionResult<Session> {
        let id = id.into();
        let path = session_path(cwd, &id).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "cannot determine session path (set HOME or NONOCLAW_HOME)",
            )
        })?;
        let header = SessionEntry::Session {
            id: id.clone(),
            cwd: cwd.to_string_lossy().to_string(),
            model: model.into(),
            started: chrono::Local::now().to_rfc3339(),
        };
        self.open_actor(path, id, Some(header), false)
    }

    /// Resume an existing session and surface any recoverable legacy damage in
    /// its snapshot. Malformed lines are skipped; valid unknown lines survive
    /// future compact rewrites.
    pub fn resume(&self, cwd: &Path, id: &str) -> SessionResult<Session> {
        let path = session_path(cwd, id).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "cannot determine session path (set HOME or NONOCLAW_HOME)",
            )
        })?;
        let fallback = SessionEntry::Session {
            id: id.to_string(),
            cwd: cwd.to_string_lossy().to_string(),
            model: String::new(),
            started: chrono::Local::now().to_rfc3339(),
        };
        self.open_actor(path, id.to_string(), Some(fallback), true)
    }

    /// Open an explicit path. This supports embedders and focused tests while
    /// still going through the process-wide single-writer registry.
    pub fn open_path(
        &self,
        path: PathBuf,
        id: impl Into<String>,
        cwd: &Path,
        model: impl Into<String>,
    ) -> SessionResult<Session> {
        let id = id.into();
        let header = SessionEntry::Session {
            id: id.clone(),
            cwd: cwd.to_string_lossy().to_string(),
            model: model.into(),
            started: chrono::Local::now().to_rfc3339(),
        };
        let must_exist = path.exists();
        self.open_actor(path, id, Some(header), must_exist)
    }

    fn open_actor(
        &self,
        path: PathBuf,
        id: String,
        fallback_header: Option<SessionEntry>,
        must_exist: bool,
    ) -> SessionResult<Session> {
        let path = absolute_path(path)?;
        let mut registry = writer_registry().lock().unwrap();
        if let Some(existing) = registry.get(&path).and_then(Weak::upgrade) {
            return Ok(Session { inner: existing });
        }
        if must_exist && !path.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("session {} not found", path.display()),
            )
            .into());
        }

        // Session transcripts contain prompts, tool output, and potentially
        // sensitive project data. Keep both the directory and existing file
        // private before the writer thread starts. New files are created with
        // the same mode in `append_value` / `rewrite`.
        ensure_session_dirs(&path)?;
        let file_lock = SessionFileLock::acquire(&path)?;
        if must_exist && !path.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("session {} not found", path.display()),
            )
            .into());
        }
        if path.exists() {
            ensure_private_file(&path)?;
        }

        let state = if path.exists() {
            SessionState::load(&path, fallback_header)?
        } else {
            SessionState::fresh(fallback_header.ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing session header")
            })?)
        };
        let (tx, rx) = mpsc::channel();
        let inner = Arc::new(SessionInner {
            id,
            path: path.clone(),
            tx,
        });
        registry.insert(path.clone(), Arc::downgrade(&inner));
        std::thread::Builder::new()
            .name(format!("session-writer-{}", inner.id))
            .spawn(move || writer_loop(path, state, rx, file_lock))?;
        Ok(Session { inner })
    }

    pub fn list_sessions(&self, cwd: &Path) -> std::io::Result<Vec<SessionInfo>> {
        let Some(dir) = project_dir(cwd) else {
            return Ok(Vec::new());
        };
        let sessions_dir = dir.join("sessions");
        let mut out = Vec::new();
        let read = match std::fs::read_dir(&sessions_dir) {
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut cache = self.list_cache.get().lock().unwrap();
        let cache = cache.entry(sessions_dir.clone()).or_default();
        let mut seen = Vec::new();
        for entry in read {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let metadata = entry.metadata()?;
            let mtime = metadata.modified().unwrap_or(std::time::UNIX_EPOCH);
            let len = metadata.len();
            let id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("")
                .to_string();
            seen.push(id.clone());
            let mtime_ms = u64::try_from(
                mtime
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_millis())
                    .unwrap_or(0),
            )
            .unwrap_or(0);
            if let Some(cached) = cache.get(&id) {
                if cached.len == len && cached.mtime_ms == mtime_ms {
                    out.push(cached.info.clone());
                    continue;
                }
            }
            let state = match SessionState::load(&path, None) {
                Ok(state) => state,
                Err(_) => continue,
            };
            let summary = if state.summary.is_empty() {
                state
                    .messages
                    .iter()
                    .find_map(|message| match &message.content {
                        nonoclaw_core::MessageContent::Text(text) => Some(text.clone()),
                        _ => None,
                    })
                    .unwrap_or_default()
            } else {
                state.summary.clone()
            };
            // The UI shows a single-line ellipsis preview; sessions restored
            // from compaction summaries otherwise ship their whole first text
            // message (often multi-KB) and the session_list frame balloons
            // past WebSocket size limits on large projects.
            let summary = truncate_chars(&summary, LIST_SUMMARY_MAX_CHARS);
            let title = state.title();
            let run_outcomes = state
                .preserved
                .iter()
                .filter(|v| v.get("kind").and_then(|k| k.as_str()) == Some("run_outcome"))
                .count();
            let info = SessionInfo {
                id: id.clone(),
                started: state.started,
                message_count: state.messages.len(),
                summary,
                title,
                tag: state.tag,
                mtime,
                run_outcomes,
            };
            cache.insert(
                id,
                CachedSessionInfo {
                    len,
                    mtime_ms,
                    info: info.clone(),
                },
            );
            out.push(info);
        }
        cache.retain(|id, _| seen.contains(id));
        out.sort_by_key(|session| std::cmp::Reverse(session.mtime));
        Ok(out)
    }

    /// The most recent session to auto-resume, skipping background-generated
    /// ones (AutoDream consolidation, bench-smoke harness runs) so the Web UI
    /// lands on the user's last working session, not a machine transcript.
    pub fn most_recent_session(&self, cwd: &Path) -> std::io::Result<Option<String>> {
        Ok(self
            .list_sessions(cwd)?
            .into_iter()
            .find(|info| {
                !matches!(
                    info.tag.as_deref(),
                    Some(DREAM_SESSION_TAG) | Some(BENCH_SMOKE_SESSION_TAG)
                )
            })
            .map(|info| info.id))
    }
}

/// Heuristic trajectory reward for one completed run (Level-1 RL label).
///
/// Signals: terminal status is authoritative (done > cancelled > error);
/// exhaustion finishes (max-turns / budget / context-limit) reduce a "done"
/// run because the agent stalled instead of converging.
pub fn run_reward(status: &str, finish_detail: &str) -> f64 {
    run_reward_labeled(status, finish_detail, &RewardSignals::default())
}

/// Objective (label-free) signals observed during a run — no LLM judge, only
/// mechanically verifiable facts from the event stream.
#[derive(Debug, Clone, Copy, Default)]
pub struct RewardSignals {
    /// Tools finishing `Succeeded`/`Repaired`.
    pub tools_ok: u32,
    /// Tools finishing `Failed`.
    pub tools_failed: u32,
}

impl RewardSignals {
    fn tool_error_rate(&self) -> Option<f64> {
        let total = self.tools_ok + self.tools_failed;
        (total >= 3).then(|| self.tools_failed as f64 / total as f64)
    }
}

/// Reward with label-free adjustments layered on the terminal-status heuristic:
/// - **verification evidence bonus** (+0.15, capped at 1.0): the transcript's
///   finish detail contains a passing test/build/lint run — the strongest
///   objective "task actually works" signal available without ground truth.
/// - **high tool error rate penalty** (−0.3 at ≥60%, −0.15 at ≥30%): a run
///   that mostly fights its tools rarely reflects good orchestration, even
///   when it technically completes.
pub fn run_reward_labeled(status: &str, finish_detail: &str, signals: &RewardSignals) -> f64 {
    let base = run_reward_base(status, finish_detail);
    if status != "done" {
        return base;
    }
    let mut reward = base;
    if verification_evidence(finish_detail) {
        reward += 0.15;
    }
    if let Some(rate) = signals.tool_error_rate() {
        if rate >= 0.6 {
            reward -= 0.3;
        } else if rate >= 0.3 {
            reward -= 0.15;
        }
    }
    reward.clamp(-1.0, 1.0)
}

fn run_reward_base(status: &str, finish_detail: &str) -> f64 {
    const DONE: f64 = 1.0;
    const CANCELLED: f64 = -0.3;
    const ERROR: f64 = -1.0;
    let d = finish_detail.to_lowercase();
    let exhaustion_penalty = if d.contains("mid-thinking") {
        // max_tokens hit while the model was still thinking — the turn
        // produced no usable output at all, yet the run still finishes as
        // "done". Same weight as max-turns exhaustion. Checked before the
        // generic branches because the engine's detail text also mentions
        // the output budget.
        0.4
    } else if d.contains("mid tool-call") {
        // Recovery-budget-exhausted mid tool-call truncation (shape B): the
        // tool never executed, no answer exists. Zero usable output, same
        // weight as mid-thinking. Checked before "budget" because the
        // exhausted detail also contains that word.
        0.4
    } else if d.contains("max turns") || d.contains("max_turns") {
        0.4
    } else if d.contains("budget") {
        0.3
    } else if d.contains("max_tokens") {
        // Bare per-turn output cap (detail produced by the engine for both a
        // genuine max_tokens stop and the graceful stream-truncation path,
        // which fabricates MaxTokens). Partial output usually survived, so
        // same weight as budget exhaustion — but never a clean 1.0.
        0.3
    } else if d.contains("context limit") || d.contains("context_limit") {
        0.2
    } else {
        0.0
    };
    match status {
        "done" => DONE - exhaustion_penalty,
        "cancelled" => CANCELLED - exhaustion_penalty * 0.5,
        _ => ERROR,
    }
}

/// Does the finish detail contain evidence of a *passing* verification run?
/// Intentionally narrow patterns to avoid false positives (e.g. "0 tests
/// passed" on an empty suite is not evidence).
fn verification_evidence(detail: &str) -> bool {
    let d = detail.to_lowercase();
    // "N passed" with N ≥ 1 (cargo/pytest/jest style), "all tests passed",
    // "tests: ok", "npm test" followed by pass markers.
    for pat in ["test result: ok", "all tests passed", "tests passed"] {
        if d.contains(pat) {
            // Guard against "0 tests passed".
            if pat == "tests passed" && d.contains("0 tests passed") {
                continue;
            }
            return true;
        }
    }
    if let Some(idx) = d.find(" passed") {
        // Look back for a digit prefix: "12 passed", "3 passed".
        let prefix = &d[..idx];
        if prefix
            .chars()
            .rev()
            .find(|c| !c.is_whitespace())
            .is_some_and(|c| c.is_ascii_digit())
            && !prefix.ends_with('0')
        {
            return true;
        }
    }
    false
}

/// Coarse failure category for a run outcome, mirroring the exhaustion
/// buckets `run_reward_base` already scores. Used by the dream brief to
/// aggregate reward by failure mode and spot category drift.
pub fn failure_category(status: &str, finish_detail: &str) -> &'static str {
    if status == "error" {
        return "error";
    }
    let d = finish_detail.to_lowercase();
    if d.contains("mid-thinking") {
        "truncation_mid_thinking"
    } else if d.contains("mid tool-call") {
        "truncation_mid_toolcall"
    } else if d.contains("max turns") || d.contains("max_turns") {
        "max_turns"
    } else if d.contains("budget") {
        "budget_exhausted"
    } else if d.contains("max_tokens") {
        "truncation_max_tokens"
    } else if d.contains("context limit") || d.contains("context_limit") {
        "context_limit"
    } else if status == "cancelled" {
        "cancelled"
    } else {
        "completed"
    }
}

struct SessionState {
    revision: u64,
    header: SessionEntry,
    /// Number of leading `preserved` entries superseded by the newest
    /// compaction boundary (the boundary line itself included). Entries
    /// before this index are verbatim history kept on disk but excluded
    /// from the live message list; `rewrite()` still writes them.
    superseded: usize,
    preserved: Vec<serde_json::Value>,
    started: Option<String>,
    summary: String,
    messages: Vec<Message>,
    custom_title: Option<String>,
    ai_title: Option<String>,
    last_prompt: Option<String>,
    tag: Option<String>,
    mode: Option<String>,
    cumulative_usage: Option<CumulativeUsageWire>,
    /// Per-root-run versioned replay batches, keyed by run_id and retained in
    /// JSONL insertion order (a duplicate run replaces the prior snapshot).
    traces: Vec<PersistedTraceWire>,
    repairs: Vec<SessionRepair>,
    needs_rewrite: bool,
}

impl SessionState {
    fn fresh(header: SessionEntry) -> Self {
        let started = match &header {
            SessionEntry::Session { started, .. } => Some(started.clone()),
            _ => None,
        };
        Self {
            revision: 0,
            header,
            superseded: 0,
            preserved: Vec::new(),
            started,
            summary: String::new(),
            messages: Vec::new(),
            custom_title: None,
            ai_title: None,
            last_prompt: None,
            tag: None,
            mode: None,
            cumulative_usage: None,
            traces: Vec::new(),
            repairs: Vec::new(),
            needs_rewrite: true,
        }
    }

    fn load(path: &Path, fallback_header: Option<SessionEntry>) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut header = None;
        let mut preserved = Vec::new();
        let mut messages = Vec::new();
        let mut started = None;
        let mut summary = String::new();
        let mut custom_title = None;
        let mut ai_title = None;
        let mut last_prompt = None;
        let mut tag = None;
        let mut mode = None;
        let mut cumulative_usage = None;
        let mut repairs = Vec::new();
        let mut revision = 0;
        let mut superseded = 0;
        let mut traces = Vec::new();
        let mut needs_rewrite = false;

        for (index, raw) in text.lines().enumerate() {
            let line_number = index + 1;
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            let value: serde_json::Value = match serde_json::from_str(line) {
                Ok(value) => value,
                Err(error) => {
                    needs_rewrite = true;
                    repairs.push(SessionRepair {
                        line: Some(line_number),
                        kind: SessionRepairKind::CorruptLine,
                        detail: format!("skipped malformed JSONL line: {error}"),
                    });
                    continue;
                }
            };
            let kind = value.get("kind").and_then(|kind| kind.as_str());
            let known = matches!(
                kind,
                Some(
                    "session"
                        | "message"
                        | "summary"
                        | "custom_title"
                        | "ai_title"
                        | "last_prompt"
                        | "tag"
                        | "mode"
                        | "cumulative_usage"
                        | "trace"
                        | "compaction_boundary"
                )
            );
            if !known {
                preserved.push(value);
                continue;
            }
            let parsed: SessionEntry = match serde_json::from_value(value.clone()) {
                Ok(entry) => entry,
                Err(error) => {
                    needs_rewrite = true;
                    repairs.push(SessionRepair {
                        line: Some(line_number),
                        kind: SessionRepairKind::InvalidEntry,
                        detail: format!("skipped invalid {kind:?} entry: {error}"),
                    });
                    continue;
                }
            };
            match parsed {
                entry @ SessionEntry::Session { .. } => {
                    if header.is_none() {
                        if let SessionEntry::Session { started: value, .. } = &entry {
                            started = Some(value.clone());
                        }
                        header = Some(entry);
                    } else {
                        preserved.push(value);
                    }
                }
                SessionEntry::Message(message) => {
                    messages.push(message);
                    preserved.push(value);
                    revision += 1;
                }
                SessionEntry::Summary { text } => {
                    summary = text;
                    preserved.push(value);
                    revision += 1;
                }
                SessionEntry::CustomTitle { title } => {
                    custom_title = Some(title);
                    preserved.push(value);
                    revision += 1;
                }
                SessionEntry::AiTitle { title } => {
                    ai_title = Some(title);
                    preserved.push(value);
                    revision += 1;
                }
                SessionEntry::LastPrompt { prompt } => {
                    last_prompt = Some(prompt);
                    preserved.push(value);
                    revision += 1;
                }
                SessionEntry::Tag { tag: value_tag } => {
                    tag = Some(value_tag);
                    preserved.push(value);
                    revision += 1;
                }
                SessionEntry::Mode { mode: value_mode } => {
                    mode = Some(value_mode);
                    preserved.push(value);
                    revision += 1;
                }
                SessionEntry::CompactionBoundary { .. } => {
                    // Append-only compaction history: the boundary and every
                    // line before it stay in `preserved` verbatim so
                    // `rewrite()` keeps them on disk, while the live message
                    // list restarts from the replacement messages that
                    // follow. Multiple boundaries simply re-clear.
                    messages.clear();
                    preserved.push(value);
                    superseded = preserved.len();
                    revision += 1;
                }
                SessionEntry::RunOutcome { .. } => {
                    // Trajectory reward labels are append-only history: keep
                    // them in `preserved` verbatim; list_sessions counts them.
                    preserved.push(value);
                }
                SessionEntry::Trace {
                    schema_version,
                    run_id,
                    events,
                } => {
                    // Missing schema_version deserializes as legacy v1. Keep
                    // the newest complete batch for duplicate root run ids.
                    traces.retain(|existing: &PersistedTraceWire| existing.run_id != run_id);
                    traces.push(PersistedTraceWire {
                        schema_version,
                        run_id,
                        events,
                    });
                    preserved.push(value);
                }
                SessionEntry::CumulativeUsage {
                    input_tokens,
                    output_tokens,
                    cache_creation_input_tokens,
                    cache_read_input_tokens,
                } => {
                    // Keep the newest CumulativeUsage entry (accumulated total).
                    cumulative_usage = Some(CumulativeUsageWire {
                        input_tokens,
                        output_tokens,
                        cache_creation_input_tokens,
                        cache_read_input_tokens,
                    });
                    preserved.push(value);
                    revision += 1;
                }
            }
        }

        let missing_header = header.is_none();
        let header = match header.or(fallback_header) {
            Some(header) => header,
            None => SessionEntry::Session {
                id: path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or("")
                    .to_string(),
                cwd: String::new(),
                model: String::new(),
                started: chrono::Local::now().to_rfc3339(),
            },
        };
        if missing_header {
            repairs.push(SessionRepair {
                line: None,
                kind: SessionRepairKind::MissingHeader,
                detail: "session header was missing; a compatible header will be restored on the next write"
                    .into(),
            });
            if started.is_none() {
                if let SessionEntry::Session { started: value, .. } = &header {
                    started = Some(value.clone());
                }
            }
        }

        let before_repair = serde_json::to_value(&messages).ok();
        crate::loop_::repair_tool_pairing(&mut messages);
        let tool_pairing_repaired = before_repair != serde_json::to_value(&messages).ok();
        if tool_pairing_repaired {
            repairs.push(SessionRepair {
                line: None,
                kind: SessionRepairKind::ToolPairing,
                detail: "removed orphaned tool_use/tool_result content from the resumed transcript"
                    .into(),
            });
            // Rebuild only the live tail; pre-boundary history stays verbatim
            // so append-only compaction never destroys it via a repair.
            let mut live = preserved.split_off(superseded);
            live.retain(|value| {
                value.get("kind").and_then(|kind| kind.as_str()) != Some("message")
            });
            preserved.append(&mut live);
            for message in &messages {
                preserved.push(serde_json::to_value(SessionEntry::Message(
                    message.clone(),
                ))?);
            }
        }

        Ok(Self {
            revision,
            header,
            preserved,
            superseded,
            started,
            summary,
            messages,
            custom_title,
            ai_title,
            last_prompt,
            tag,
            mode,
            cumulative_usage,
            traces,
            repairs,
            needs_rewrite: needs_rewrite || missing_header || tool_pairing_repaired,
        })
    }

    fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            revision: self.revision,
            started: self.started.clone(),
            summary: self.summary.clone(),
            messages: self.messages.clone(),
            display_messages: self.display_messages(),
            title: self.title(),
            tag: self.tag.clone(),
            mode: self.mode.clone(),
            cumulative_usage: self.cumulative_usage.clone(),
            traces: self.traces.clone(),
            repairs: self.repairs.clone(),
        }
    }

    fn display_messages(&self) -> Vec<Message> {
        const SUMMARY_TAG: &str = "<conversation_history_summary>";
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();

        // `preserved` is the append-only JSONL history. It contains the
        // original messages, compaction boundaries, and the replacement tail
        // appended by each compaction. Replaying every message and de-duping
        // by its serialized value restores the readable transcript without
        // exposing the internal summary message. This list is sent only to
        // the browser and is never fed back into the engine prompt.
        for value in &self.preserved {
            if value.get("kind").and_then(|kind| kind.as_str()) != Some("message") {
                continue;
            }
            if let Ok(message) = serde_json::from_value::<Message>(value.clone()) {
                if !matches!(&message.content, nonoclaw_core::MessageContent::Text(text) if text.contains(SUMMARY_TAG))
                    && seen.insert(value.to_string())
                {
                    out.push(message);
                }
            }
        }

        // Legacy or not-yet-persisted sessions may have no preserved lines.
        // Still filter the internal marker from the fallback transcript.
        if out.is_empty() {
            self.messages
                .iter()
                .filter(|message| {
                    !matches!(&message.content, nonoclaw_core::MessageContent::Text(text) if text.contains(SUMMARY_TAG))
                })
                .cloned()
                .collect()
        } else {
            out
        }
    }

    fn title(&self) -> Option<String> {
        self.custom_title
            .clone()
            .or_else(|| self.ai_title.clone())
            .or_else(|| {
                self.last_prompt
                    .as_ref()
                    .map(|prompt| prompt.chars().take(200).collect())
            })
    }

    fn append_metadata(&mut self, entry: &SessionEntry) {
        match entry {
            SessionEntry::Summary { text } => self.summary = text.clone(),
            SessionEntry::CustomTitle { title } => self.custom_title = Some(title.clone()),
            SessionEntry::AiTitle { title } => self.ai_title = Some(title.clone()),
            SessionEntry::LastPrompt { prompt } => self.last_prompt = Some(prompt.clone()),
            SessionEntry::Tag { tag } => self.tag = Some(tag.clone()),
            SessionEntry::Mode { mode } => self.mode = Some(mode.clone()),
            // RunOutcome entries are already pushed verbatim by the caller's
            // in-memory state; nothing to fold into snapshot fields.
            SessionEntry::RunOutcome { .. } => {}
            SessionEntry::Trace {
                schema_version,
                run_id,
                events,
            } => {
                self.traces.retain(|existing| existing.run_id != *run_id);
                self.traces.push(PersistedTraceWire {
                    schema_version: *schema_version,
                    run_id: run_id.clone(),
                    events: events.clone(),
                });
            }
            SessionEntry::CumulativeUsage {
                input_tokens,
                output_tokens,
                cache_creation_input_tokens,
                cache_read_input_tokens,
            } => {
                self.cumulative_usage = Some(CumulativeUsageWire {
                    input_tokens: *input_tokens,
                    output_tokens: *output_tokens,
                    cache_creation_input_tokens: *cache_creation_input_tokens,
                    cache_read_input_tokens: *cache_read_input_tokens,
                });
            }
            SessionEntry::Session { .. } | SessionEntry::Message(_) => {}
            // Boundaries are only ever appended by ReplaceAfterCompact, which
            // updates in-memory state itself; no metadata folding needed.
            SessionEntry::CompactionBoundary { .. } => {}
        }
    }
}

fn writer_loop(
    path: PathBuf,
    mut state: SessionState,
    rx: mpsc::Receiver<SessionCommand>,
    _file_lock: SessionFileLock,
) {
    while let Ok(command) = rx.recv() {
        match command {
            SessionCommand::Snapshot(reply) => {
                let _ = reply.send(Ok(state.snapshot()));
            }
            SessionCommand::HistoryPage {
                before,
                limit,
                reply,
            } => {
                // Pure read over the in-memory message list: messages
                // strictly before index `before`, ascending, capped at
                // `limit`. Cloning the page keeps the writer's state intact.
                let start = before.saturating_sub(limit);
                let page = state.messages[start..before.min(state.messages.len())].to_vec();
                let _ = reply.send(Ok(SessionHistoryPage {
                    revision: state.revision,
                    remaining: start,
                    messages: page,
                }));
            }
            SessionCommand::AppendMessage(message, reply) => {
                let entry = SessionEntry::Message(message.clone());
                let result = mutate_append(&path, &mut state, &entry).inspect(|_| {
                    state.messages.push(message);
                });
                let _ = reply.send(result);
            }
            SessionCommand::AppendMetadata(entry, reply) => {
                let result = mutate_append(&path, &mut state, &entry).inspect(|_| {
                    state.append_metadata(&entry);
                });
                let _ = reply.send(result);
            }
            SessionCommand::ReplaceAfterCompact {
                messages,
                expected_revision,
                reply,
            } => {
                let result = if state.revision != expected_revision {
                    Err(SessionError::RevisionConflict {
                        expected: expected_revision,
                        current: state.revision,
                    })
                } else {
                    (|| {
                        // Append-only compaction: the superseded transcript
                        // stays in the file, verbatim, behind a boundary
                        // marker; the live message list restarts after it
                        // (see `load` / `superseded`). The file is rewritten
                        // only when repairs are pending.
                        let boundary = serde_json::to_value(SessionEntry::CompactionBoundary {
                            revision: state.revision,
                        })?;
                        let mut pushed = 0usize;
                        let outcome =
                            (|| -> SessionResult<()> {
                                state.preserved.push(boundary);
                                pushed += 1;
                                for message in &messages {
                                    state.preserved.push(serde_json::to_value(
                                        SessionEntry::Message(message.clone()),
                                    )?);
                                    pushed += 1;
                                }
                                if state.needs_rewrite || !path.exists() {
                                    rewrite(&path, &state)?;
                                    state.needs_rewrite = false;
                                } else {
                                    let start = state.preserved.len() - pushed;
                                    for value in &state.preserved[start..] {
                                        append_value(&path, value)?;
                                    }
                                }
                                Ok(())
                            })();
                        if let Err(error) = outcome {
                            for _ in 0..pushed {
                                state.preserved.pop();
                            }
                            return Err(error);
                        }
                        state.superseded = state.preserved.len() - messages.len();
                        state.messages = messages;
                        state.revision += 1;
                        Ok(state.revision)
                    })()
                };
                let _ = reply.send(result);
            }
            SessionCommand::Clear(reply) => {
                let result = (|| {
                    let cleared = SessionState {
                        revision: state.revision,
                        header: state.header.clone(),
                        preserved: Vec::new(),
                        superseded: 0,
                        started: state.started.clone(),
                        summary: String::new(),
                        messages: Vec::new(),
                        custom_title: None,
                        ai_title: None,
                        last_prompt: None,
                        tag: None,
                        mode: None,
                        cumulative_usage: state.cumulative_usage.clone(),
                        traces: Vec::new(),
                        repairs: state.repairs.clone(),
                        needs_rewrite: false,
                    };
                    rewrite(&path, &cleared)?;
                    let next_revision = state.revision + 1;
                    state = cleared;
                    state.revision = next_revision;
                    Ok(next_revision)
                })();
                let _ = reply.send(result);
            }
        }
    }
}

fn mutate_append(
    path: &Path,
    state: &mut SessionState,
    entry: &SessionEntry,
) -> SessionResult<u64> {
    let value = serde_json::to_value(entry)?;
    if state.needs_rewrite || !path.exists() {
        state.preserved.push(value);
        if let Err(error) = rewrite(path, state) {
            state.preserved.pop();
            return Err(error.into());
        }
        state.needs_rewrite = false;
    } else {
        append_value(path, &value)?;
        state.preserved.push(value);
    }
    state.revision += 1;
    Ok(state.revision)
}

impl SessionReader for Session {
    fn tool_result(&self, tool_use_id: &str) -> Option<RecoveredToolResult> {
        Session::tool_result(self, tool_use_id)
    }
}

/// Scan the session JSONL on disk for the tool-result block matching
/// `tool_use_id`. Later lines win: if the same id was persisted twice (e.g.
/// a repair rewrite), the last occurrence is the canonical one.
fn read_tool_result(path: &Path, tool_use_id: &str) -> Option<RecoveredToolResult> {
    use std::io::BufRead;
    let file = std::fs::File::open(path).ok()?;
    std::io::BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<SessionEntry>(&line).ok())
        .filter_map(|entry| match entry {
            SessionEntry::Message(Message {
                content: nonoclaw_core::MessageContent::Blocks(blocks),
                ..
            }) => blocks.into_iter().find_map(|block| match block {
                nonoclaw_core::ContentBlock::ToolResult {
                    tool_use_id: id,
                    content,
                    is_error,
                    ..
                } if id == tool_use_id => Some(RecoveredToolResult {
                    text: match content {
                        nonoclaw_core::ToolResultContent::Text(s) => s,
                        nonoclaw_core::ToolResultContent::Blocks(inner) => inner
                            .into_iter()
                            .filter_map(|b| match b {
                                nonoclaw_core::ContentBlock::Text { text, .. } => Some(text),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                    },
                    is_error: is_error.unwrap_or(false),
                }),
                _ => None,
            }),
            _ => None,
        })
        .last()
}

fn append_value(path: &Path, value: &serde_json::Value) -> std::io::Result<()> {
    ensure_session_dirs(path)?;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true).read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    ensure_private_file(path)?;
    serde_json::to_writer(&mut file, value)?;
    file.write_all(b"\n")?;
    file.flush()?;
    // A successful append is an acknowledged session mutation. Make it
    // durable before reporting success so a crash cannot silently discard
    // the latest prompt, tool result, or permission metadata.
    file.sync_all()
}

fn rewrite(path: &Path, state: &SessionState) -> std::io::Result<()> {
    ensure_session_dirs(path)?;
    let temp = path.with_extension(format!("jsonl.tmp-{}", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        serde_json::to_writer(&mut file, &state.header)?;
        file.write_all(b"\n")?;
        for value in &state.preserved {
            serde_json::to_writer(&mut file, value)?;
            file.write_all(b"\n")?;
        }
        file.flush()?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        ensure_private_file(path)?;
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            // Persist the rename itself, not only the temporary file's bytes.
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn ensure_session_dirs(path: &Path) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    ensure_private_dir(parent)?;
    // `sessions` is the canonical leaf under a project directory. Protect the
    // project directory too so opaque project IDs and transcript names cannot
    // be enumerated by another local user. Arbitrary `open_path` parents are
    // left alone beyond their immediate directory.
    if parent.file_name().and_then(|name| name.to_str()) == Some("sessions") {
        if let Some(project) = parent.parent() {
            ensure_private_dir(project)?;
            if project
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("v2-"))
            {
                if let Some(projects) = project.parent() {
                    ensure_private_dir(projects)?;
                }
            }
        }
    }
    Ok(())
}

fn ensure_private_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)?.permissions();
        permissions.set_mode(0o600);
        std::fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn absolute_path(path: PathBuf) -> std::io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

/// Resolve the root directory for session storage (`$NONOCLAW_HOME` or `~/.nonoclaw`).
pub fn home_root() -> Option<PathBuf> {
    nonoclaw_core::nonoclaw_data_dir()
}

/// The per-project directory holding that cwd's sessions.
pub fn project_dir(cwd: &Path) -> Option<PathBuf> {
    let root = home_root()?;
    Some(nonoclaw_tools::project_storage_dir(&root, cwd))
}

/// The path of a specific session's JSONL file.
pub fn session_path(cwd: &Path, id: &str) -> Option<PathBuf> {
    Some(
        project_dir(cwd)?
            .join("sessions")
            .join(format!("{id}.jsonl")),
    )
}

/// Session-list previews are capped so one frame stays well under WebSocket
/// message limits regardless of how many sessions a project accumulated.
const LIST_SUMMARY_MAX_CHARS: usize = 240;

/// Cap a string at `max` chars (UTF-8 aware), appending an ellipsis.
fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn new_session_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nonoclaw_core::{ContentBlock, MessageContent, Role, RunEvent};

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nonoclaw-session-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn open_temp() -> (PathBuf, Session) {
        let path = tempdir().join("session.jsonl");
        let session = SessionService::new()
            .open_path(path.clone(), "id-1", Path::new("/proj"), "model-x")
            .unwrap();
        (path, session)
    }

    #[test]
    fn project_id_handles_absolute_paths() {
        let path = Path::new("/home/baohx/NonoClaw");
        assert!(nonoclaw_tools::project_id(path).starts_with("v2-"));
    }

    #[test]
    fn project_storage_ids_do_not_collide_after_path_sanitization() {
        assert_ne!(
            nonoclaw_tools::project_id(Path::new("/a/b")),
            nonoclaw_tools::project_id(Path::new("/a-b"))
        );
    }

    #[test]
    fn session_lock_rejects_a_live_owner_and_releases_on_drop() {
        let root = tempdir();
        let path = root.join("session.jsonl");
        let first = SessionFileLock::acquire(&path).unwrap();
        let error = match SessionFileLock::acquire(&path) {
            Ok(_) => panic!("a second writer acquired the session lock"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        drop(first);
        SessionFileLock::acquire(&path).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn session_lock_recovers_an_orphaned_pid_marker() {
        let root = tempdir();
        let path = root.join("session.jsonl");
        std::fs::write(session_lock_path(&path), "4294967294 0\n").unwrap();
        let _lock = SessionFileLock::acquire(&path).unwrap();
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn session_storage_is_private_by_default() {
        use std::os::unix::fs::PermissionsExt;

        let (path, session) = open_temp().await;
        session.write_mode("private").await.unwrap();
        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        let parent_mode = std::fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
        assert_eq!(parent_mode, 0o700);

        let tree = tempdir().join("projects/v2-test/sessions");
        let nested_path = tree.join("nested.jsonl");
        ensure_session_dirs(&nested_path).unwrap();
        let project_mode = std::fs::metadata(tree.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let projects_mode = std::fs::metadata(tree.parent().unwrap().parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(project_mode, 0o700);
        assert_eq!(projects_mode, 0o700);
    }

    /// `RecoverToolResult` backing store: the persisted tool result for an id
    /// is readable from the session JSONL — both content shapes, error flag,
    /// last-write-wins on duplicate ids, and `None` for unknown ids.
    #[tokio::test]
    async fn tool_result_reads_persisted_entries_from_disk() {
        use nonoclaw_core::{ContentBlock, MessageContent, Role, ToolResultContent};
        let (path, session) = open_temp().await;
        let result_block = |id: &str, text: &str| ContentBlock::ToolResult {
            tool_use_id: id.to_string(),
            content: ToolResultContent::Text(text.to_string()),
            is_error: None,
            cache_control: None,
        };
        session
            .append(Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![result_block("t1", "hello world")]),
                ts: None,
            })
            .await
            .unwrap();
        session
            .append(Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![ContentBlock::ToolResult {
                    tool_use_id: "t2".to_string(),
                    content: ToolResultContent::Blocks(vec![ContentBlock::Text {
                        text: "part-a".into(),
                        cache_control: None,
                    }]),
                    is_error: Some(true),
                    cache_control: None,
                }]),
                ts: None,
            })
            .await
            .unwrap();
        // Duplicate id: the later write must win.
        session
            .append(Message {
                role: Role::User,
                content: MessageContent::Blocks(vec![result_block("t1", "v2")]),
                ts: None,
            })
            .await
            .unwrap();
        let t1 = session.tool_result("t1").expect("t1 persisted");
        assert_eq!(t1.text, "v2");
        assert!(!t1.is_error);
        let t2 = session.tool_result("t2").expect("t2 persisted");
        assert_eq!(t2.text, "part-a");
        assert!(t2.is_error);
        assert!(session.tool_result("missing").is_none());
        drop(path);
    }

    /// Level-1 RL labels: run outcomes persist as metadata entries, are
    /// counted by list_sessions, and reward scoring matches the documented
    /// heuristic (done=1, exhaustion penalties, cancelled=-0.3, error=-1).
    #[tokio::test]
    async fn list_sessions_cache_updates_on_append() {
        let _env_guard = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let cwd = tempdir();
        let service = SessionService::new();
        let s = service.create(&cwd, "cached-session", "model-x").unwrap();
        s.append(Message::user(MessageContent::from_text("first")))
            .await
            .unwrap();

        let first = service.list_sessions(&cwd).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].message_count, 1, "message appended");

        // Second listing is served from the fingerprint cache and must agree.
        let cached = service.list_sessions(&cwd).unwrap();
        assert_eq!(cached[0].message_count, 1);

        // A later append changes the file → fingerprint differs → reparsed.
        s.append(Message::user(MessageContent::from_text("second")))
            .await
            .unwrap();
        let second = service.list_sessions(&cwd).unwrap();
        assert_eq!(
            second[0].message_count, 2,
            "cache must invalidate when the JSONL changes"
        );

        // Deleted files drop out of the cache.
        let path = s.path().to_path_buf();
        drop(s);
        std::fs::remove_file(&path).unwrap();
        let third = service.list_sessions(&cwd).unwrap();
        assert!(third.is_empty(), "deleted session still listed");
    }

    #[tokio::test]
    async fn trace_batch_roundtrips_through_disk() {
        let _env_guard = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let cwd = tempdir();
        let service = SessionService::new();
        let s = service.create(&cwd, "trace-session", "model-x").unwrap();

        let envelope = |sequence: u64, ms: u64| {
            nonoclaw_core::EventEnvelope::at(
                "run-1",
                None,
                "trace-session",
                0,
                sequence,
                ms,
                RunEvent::ThinkingState {
                    active: false,
                    turn: 1,
                },
            )
        };
        let events = vec![envelope(1, 1_000), envelope(2, 2_500)];
        s.write_trace("run-1", events).await.unwrap();

        // Freshly read snapshot exposes the trace batch.
        let snapshot = s.snapshot().await.unwrap();
        assert_eq!(snapshot.traces.len(), 1);
        assert_eq!(snapshot.traces[0].run_id, "run-1");
        assert_eq!(snapshot.traces[0].events.len(), 2);

        // And it survives a full reopen from disk (JSONL parse).
        let path = s.path().to_path_buf();
        drop(s);
        let reopened = service
            .open_path(path, "trace-session", &cwd, "model-x")
            .unwrap();
        let reopened_snapshot = reopened.snapshot().await.unwrap();
        assert_eq!(
            reopened_snapshot.traces.len(),
            1,
            "trace batch must survive reopen"
        );
        let batch = &reopened_snapshot.traces[0];
        assert_eq!(batch.run_id, "run-1");
        assert_eq!(batch.events.len(), 2);
        assert_eq!(batch.events[0].timestamp_ms, 1_000);
        assert_eq!(batch.events[1].sequence, 2);

        // A re-write for the same run_id replaces, not duplicates.
        reopened
            .write_trace("run-1", vec![envelope(1, 9_999)])
            .await
            .unwrap();
        let deduped = reopened.snapshot().await.unwrap();
        assert_eq!(deduped.traces.len(), 1);
        assert_eq!(deduped.traces[0].events.len(), 1);
        assert_eq!(deduped.traces[0].events[0].timestamp_ms, 9_999);
    }

    #[tokio::test]
    async fn run_outcome_persists_and_scores() {
        let _env_guard = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let cwd = tempdir();
        let service = SessionService::new();
        let s = service.create(&cwd, "rl-session", "model-x").unwrap();
        s.append(Message::user(MessageContent::from_text("task")))
            .await
            .unwrap();

        let usage = nonoclaw_core::usage::Usage {
            input_tokens: 10_000,
            cache_read_input_tokens: 9_000,
            ..Default::default()
        };
        s.write_run_outcome("run-1", "done", 1.0, 4, "all good", &usage, "anthropic")
            .await
            .unwrap();
        s.write_run_outcome(
            "run-2",
            "error",
            -1.0,
            0,
            "provider 500",
            &Default::default(),
            "openai",
        )
        .await
        .unwrap();

        let infos = service.list_sessions(&cwd).unwrap();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].run_outcomes, 2, "both outcome labels counted");

        // Cache stats round-trip through the JSONL.
        let raw = std::fs::read_to_string(s.path()).unwrap();
        let outcome_line = raw
            .lines()
            .find(|l| l.contains("\"run-1\""))
            .expect("run-1 outcome line");
        assert!(
            outcome_line.contains("\"input_tokens\":10000"),
            "input tokens persisted: {outcome_line}"
        );
        assert!(
            outcome_line.contains("\"cache_read_tokens\":9000"),
            "cache read tokens persisted: {outcome_line}"
        );
        // Old shape (no cache fields) still deserializes.
        let legacy = serde_json::from_str::<SessionEntry>(
            "{\"kind\":\"run_outcome\",\"run_id\":\"old\",\"status\":\"done\",\"reward\":1.0,\"turns\":2,\"detail\":\"ok\"}",
        )
        .expect("legacy run_outcome parses");
        match legacy {
            SessionEntry::RunOutcome {
                input_tokens,
                cache_read_tokens,
                ..
            } => {
                assert_eq!(input_tokens, 0);
                assert_eq!(cache_read_tokens, 0);
            }
            other => panic!("wrong variant: {other:?}"),
        }

        // Reward heuristic anchors.
        assert_eq!(run_reward("done", "completed"), 1.0);
        assert_eq!(failure_category("done", "completed"), "completed");
        assert_eq!(failure_category("done", "max turns reached"), "max_turns");
        assert_eq!(
            failure_category(
                "done",
                "stream interrupted mid tool-call; recovery budget exhausted"
            ),
            "truncation_mid_toolcall"
        );
        assert_eq!(
            failure_category("cancelled", "user requested cancellation"),
            "cancelled"
        );
        assert_eq!(failure_category("error", "provider 500"), "error");
        assert_eq!(run_reward("done", "max turns reached"), 0.6);
        assert_eq!(run_reward("done", "budget exceeded"), 0.7);
        assert_eq!(run_reward("done", "context limit"), 0.8);
        assert_eq!(
            run_reward("done", "model stop reason: max_tokens (truncated mid-thinking; per-turn output budget exhausted before any answer)"),
            0.6,
            "mid-thinking truncation penalized like max-turns exhaustion"
        );
        assert_eq!(
            run_reward("done", "model stop reason: max_tokens (stream interrupted mid tool-call; recovery budget exhausted)"),
            0.6,
            "exhausted mid tool-call truncation: zero usable output, penalized like mid-thinking"
        );
        assert_eq!(
            run_reward("done", "model stop reason: max_tokens"),
            0.7,
            "bare max_tokens (turn budget hit, but partial output survived) penalized like budget exhaustion"
        );
        assert_eq!(run_reward("cancelled", "user pressed stop"), -0.3);
        assert_eq!(run_reward("error", "boom"), -1.0);

        // Label-free adjustments (only apply to done runs).
        let ok = RewardSignals {
            tools_ok: 10,
            tools_failed: 0,
        };
        let mixed = RewardSignals {
            tools_ok: 5,
            tools_failed: 3,
        };
        let hostile = RewardSignals {
            tools_ok: 2,
            tools_failed: 5,
        };
        // Verification evidence bonus, capped at 1.0.
        assert_eq!(
            run_reward_labeled(
                "done",
                "test result: ok. 12 passed",
                &RewardSignals::default()
            ),
            1.0
        );
        assert_eq!(
            run_reward_labeled("done", "3 passed", &RewardSignals::default()),
            1.0
        );
        assert_eq!(
            run_reward_labeled("done", "0 tests passed", &RewardSignals::default()),
            1.0,
            "empty suite is not evidence"
        );
        assert_eq!(
            run_reward_labeled("done", "completed", &RewardSignals::default()),
            1.0
        );
        // High tool error rate penalizes even a clean finish.
        assert!((run_reward_labeled("done", "completed", &hostile) - 0.7).abs() < 1e-9);
        assert!((run_reward_labeled("done", "completed", &mixed) - 0.85).abs() < 1e-9);
        assert_eq!(
            run_reward_labeled("done", "completed", &ok),
            1.0,
            "few tools → no rate judgment"
        );
        // Non-done runs keep the base label untouched.
        assert_eq!(run_reward_labeled("error", "boom", &hostile), -1.0);
    }

    #[tokio::test]
    async fn most_recent_session_skips_dream_tagged_sessions() {
        // Session paths resolve through `NONOCLAW_HOME`/`HOME` read *at call
        // time*. Other engine tests (settings/skills/toolchain) briefly flip
        // those vars; without the shared env lock a flip can land between
        // `create` and `most_recent_session` here, sending storage to a
        // different root and failing the assertion. Pinning the var also
        // keeps stray sessions out of the real `~/.nonoclaw`.
        let _env_guard = crate::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = tempdir();
        let saved_home = std::env::var_os("NONOCLAW_HOME");
        std::env::set_var("NONOCLAW_HOME", &home);
        let cwd = tempdir();
        let service = SessionService::new();

        let work = service.create(&cwd, "work-session", "model-x").unwrap();
        work.append(Message::user(MessageContent::from_text("day job")))
            .await
            .unwrap();

        // Dream runs later (newer mtime) but is machine-generated.
        let dream = service.create(&cwd, "dream-session", "model-x").unwrap();
        dream
            .append(Message::user(MessageContent::from_text("consolidating")))
            .await
            .unwrap();
        dream.write_tag(DREAM_SESSION_TAG).await.unwrap();

        let picked = service.most_recent_session(&cwd).unwrap();
        assert_eq!(
            picked.as_deref(),
            Some("work-session"),
            "auto-resume must not land on a dream transcript"
        );

        // Bench-smoke harness sessions (spawned after every dream by
        // bench_validate_facts) are machine-generated the same way.
        let smoke = service
            .create(&cwd, "bench-smoke-session", "model-x")
            .unwrap();
        smoke
            .append(Message::user(MessageContent::from_text("task")))
            .await
            .unwrap();
        smoke.write_tag(BENCH_SMOKE_SESSION_TAG).await.unwrap();
        assert_eq!(
            service.most_recent_session(&cwd).unwrap().as_deref(),
            Some("work-session"),
            "auto-resume must not land on a bench-smoke transcript"
        );

        // All-dream projects (fresh install, dream ran before any work)
        // resolve to None so the UI falls through to a new session.
        let only_dream_cwd = tempdir();
        let only = service
            .create(&only_dream_cwd, "dream-only", "model-x")
            .unwrap();
        only.append(Message::user(MessageContent::from_text("z")))
            .await
            .unwrap();
        only.write_tag(DREAM_SESSION_TAG).await.unwrap();
        assert_eq!(service.most_recent_session(&only_dream_cwd).unwrap(), None);

        // Restore the environment before releasing the lock.
        match saved_home {
            Some(v) => std::env::set_var("NONOCLAW_HOME", v),
            None => std::env::remove_var("NONOCLAW_HOME"),
        }
    }

    #[tokio::test]
    async fn write_load_roundtrip_and_metadata_compatibility() {
        let (path, session) = open_temp().await;
        session
            .append(Message::user(MessageContent::from_text("hello")))
            .await
            .unwrap();
        session
            .append(Message::assistant(MessageContent::from_text("hi there")))
            .await
            .unwrap();
        session.write_summary("summary").await.unwrap();
        session.write_ai_title("generated").await.unwrap();
        session.write_custom_title("pinned").await.unwrap();
        session.write_last_prompt("fallback").await.unwrap();
        session.write_tag("keep").await.unwrap();
        session.write_mode("plan").await.unwrap();

        let snapshot = session.snapshot().await.unwrap();
        assert_eq!(snapshot.messages.len(), 2);
        assert_eq!(snapshot.messages[0].role, Role::User);
        assert_eq!(snapshot.messages[1].role, Role::Assistant);
        assert_eq!(snapshot.summary, "summary");
        assert_eq!(snapshot.title.as_deref(), Some("pinned"));
        assert_eq!(snapshot.tag.as_deref(), Some("keep"));
        assert_eq!(snapshot.mode.as_deref(), Some("plan"));
        assert_eq!(snapshot.revision, 8);
        assert_eq!(std::fs::read_to_string(path).unwrap().lines().count(), 9);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_appends_have_one_total_jsonl_order_and_monotonic_revisions() {
        // **Validates: Requirements 8.1**
        let (path, session) = open_temp().await;
        let mut tasks = Vec::new();
        for value in 0..64_u64 {
            let session = session.clone();
            tasks.push(tokio::spawn(async move {
                let revision = session
                    .append(Message::user(MessageContent::from_text(format!(
                        "message-{value}"
                    ))))
                    .await
                    .unwrap();
                (revision, value)
            }));
        }
        let mut completed = Vec::new();
        for task in tasks {
            completed.push(task.await.unwrap());
        }
        completed.sort_by_key(|(revision, _)| *revision);
        assert_eq!(
            completed
                .iter()
                .map(|(revision, _)| *revision)
                .collect::<Vec<_>>(),
            (1..=64).collect::<Vec<_>>()
        );

        let snapshot = session.snapshot().await.unwrap();
        assert_eq!(snapshot.revision, 64);
        let ordered_values: Vec<u64> = snapshot
            .messages
            .iter()
            .map(|message| match &message.content {
                MessageContent::Text(text) => text.trim_start_matches("message-").parse().unwrap(),
                _ => panic!("expected text"),
            })
            .collect();
        assert_eq!(
            ordered_values,
            completed
                .iter()
                .map(|(_, value)| *value)
                .collect::<Vec<_>>()
        );
        assert_eq!(std::fs::read_to_string(path).unwrap().lines().count(), 65);
    }

    #[tokio::test]
    async fn corrupt_legacy_lines_are_skipped_and_repairs_are_surfaced() {
        // **Validates: Requirements 8.5**
        let dir = tempdir();
        let path = dir.join("legacy.jsonl");
        std::fs::write(
            &path,
            concat!(
                "{\"kind\":\"session\",\"id\":\"legacy\",\"cwd\":\"/proj\",\"model\":\"m\",\"started\":\"2024-01-01T00:00:00Z\"}\n",
                "not-json\n",
                "{\"kind\":\"message\",\"role\":\"user\",\"content\":\"hello\"}\n",
                "{\"kind\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"tool_use\",\"id\":\"orphan\",\"name\":\"Read\",\"input\":{}}]}\n",
                "{\"kind\":\"future_entry\",\"value\":1}\n",
                "{\"kind\":\"custom_title\",\"title\":\"Pinned title\"}\n"
            ),
        )
        .unwrap();
        let session = SessionService::new()
            .open_path(path.clone(), "legacy", Path::new("/proj"), "m")
            .unwrap();
        let snapshot = session.snapshot().await.unwrap();
        assert_eq!(snapshot.messages.len(), 1);
        assert_eq!(snapshot.title.as_deref(), Some("Pinned title"));
        assert!(snapshot
            .repairs
            .iter()
            .any(|repair| repair.kind == SessionRepairKind::CorruptLine));
        assert!(snapshot
            .repairs
            .iter()
            .any(|repair| repair.kind == SessionRepairKind::ToolPairing));

        session
            .append(Message::assistant(MessageContent::from_text("recovered")))
            .await
            .unwrap();
        let rewritten = std::fs::read_to_string(path).unwrap();
        assert!(!rewritten.contains("not-json"));
        assert!(rewritten.contains("future_entry"));
        assert!(!rewritten.contains("orphan"));
    }

    #[tokio::test]
    async fn clear_replace_and_append_are_atomic_revision_commands() {
        // **Validates: Requirements 3.7, 8.1, 8.4**
        let (path, session) = open_temp().await;
        assert_eq!(
            session
                .append(Message::user(MessageContent::from_text("before")))
                .await
                .unwrap(),
            1
        );
        let replacement = vec![Message::user(MessageContent::from_text("compacted"))];
        assert_eq!(
            session
                .replace_after_compact(replacement.clone(), 1)
                .await
                .unwrap(),
            2
        );
        assert!(matches!(
            session.replace_after_compact(Vec::new(), 1).await,
            Err(SessionError::RevisionConflict {
                expected: 1,
                current: 2
            })
        ));
        assert_eq!(
            session
                .append(Message::assistant(MessageContent::from_text("after")))
                .await
                .unwrap(),
            3
        );
        assert_eq!(session.clear().await.unwrap(), 4);
        assert_eq!(
            session
                .append(Message::user(MessageContent::from_text("fresh")))
                .await
                .unwrap(),
            5
        );

        let snapshot = session.snapshot().await.unwrap();
        assert_eq!(snapshot.revision, 5);
        assert_eq!(snapshot.messages.len(), 1);
        assert!(matches!(
            &snapshot.messages[0].content,
            MessageContent::Text(text) if text == "fresh"
        ));
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["kind"], "session");
        assert_eq!(lines[1]["content"], "fresh");
    }

    #[tokio::test]
    async fn compaction_is_append_only_and_history_survives() {
        let (path, session) = open_temp().await;
        session
            .append(Message::user(MessageContent::from_text("old-1")))
            .await
            .unwrap();
        session
            .append(Message::user(MessageContent::from_text("old-2")))
            .await
            .unwrap();
        let replacement = vec![Message::user(MessageContent::from_text(
            "<conversation_history_summary>\nsummary\n</conversation_history_summary>",
        ))];
        assert_eq!(
            session.replace_after_compact(replacement, 2).await.unwrap(),
            3
        );
        session
            .append(Message::user(MessageContent::from_text("new-1")))
            .await
            .unwrap();

        // Live view: summary + post-compaction messages only.
        let snapshot = session.snapshot().await.unwrap();
        assert_eq!(snapshot.revision, 4);
        assert_eq!(snapshot.messages.len(), 2);
        assert!(matches!(
            &snapshot.messages[0].content,
            MessageContent::Text(text) if text.contains("<conversation_history_summary>")
        ));
        assert!(matches!(
            &snapshot.messages[1].content,
            MessageContent::Text(text) if text == "new-1"
        ));
        assert_eq!(snapshot.display_messages.len(), 3);
        let display_texts: Vec<_> = snapshot
            .display_messages
            .iter()
            .filter_map(|message| match &message.content {
                MessageContent::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(display_texts, vec!["old-1", "old-2", "new-1"]);

        // Disk keeps everything: header, old messages, boundary, replacement,
        // post-compaction append — in file order.
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 6);
        assert_eq!(lines[0]["kind"], "session");
        assert_eq!(lines[1]["content"], "old-1");
        assert_eq!(lines[2]["content"], "old-2");
        assert_eq!(lines[3]["kind"], "compaction_boundary");
        assert_eq!(lines[3]["revision"], 2);
        assert!(lines[4]["content"]
            .as_str()
            .unwrap()
            .contains("<conversation_history_summary>"));
        assert_eq!(lines[5]["content"], "new-1");

        // Reopen: load() must replay the same split — live messages restart
        // after the boundary, history stays on disk, revisions continue.
        drop(session);
        let reopened = SessionService::new()
            .open_path(path.clone(), "id-1", Path::new("/proj"), "model-x")
            .unwrap();
        let resnap = reopened.snapshot().await.unwrap();
        assert_eq!(resnap.revision, 5);
        assert_eq!(resnap.messages.len(), 2);
        assert!(matches!(
            &resnap.messages[0].content,
            MessageContent::Text(text) if text.contains("<conversation_history_summary>")
        ));
        assert!(matches!(
            &resnap.messages[1].content,
            MessageContent::Text(text) if text == "new-1"
        ));
        assert_eq!(resnap.display_messages.len(), 3);
        assert_eq!(
            reopened
                .append(Message::user(MessageContent::from_text("new-2")))
                .await
                .unwrap(),
            6
        );

        // Second compaction after reopen: another boundary, first boundary's
        // history still on disk, live view restarts again. (Reloaded revision
        // replays every persisted line: 2 old messages + boundary + summary +
        // new-1 = 5, then new-2 = 6.)
        let replacement2 = vec![Message::user(MessageContent::from_text(
            "<conversation_history_summary>\nsummary-2\n</conversation_history_summary>",
        ))];
        assert_eq!(
            reopened
                .replace_after_compact(replacement2, 6)
                .await
                .unwrap(),
            7
        );
        let re2 = reopened.snapshot().await.unwrap();
        assert_eq!(re2.messages.len(), 1);
        assert!(matches!(
            &re2.messages[0].content,
            MessageContent::Text(text) if text.contains("summary-2")
        ));
        assert_eq!(re2.display_messages.len(), 4);
        let lines2: Vec<serde_json::Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines2.len(), 9);
        assert_eq!(lines2[5]["content"], "new-1");
        assert_eq!(lines2[6]["content"], "new-2");
        assert_eq!(lines2[7]["kind"], "compaction_boundary");
        assert_eq!(lines2[7]["revision"], 6);
        assert!(lines2[8]["content"].as_str().unwrap().contains("summary-2"));

        // A repair-driven rewrite after compaction must not lose history:
        // reopen with a dangling tool_use (no result) triggers
        // tool_pairing_repaired → needs_rewrite; the next append rewrites the
        // file and must still contain every historical line.
        drop(reopened);
        let (dangle_path, dangling) = open_temp().await;
        dangling
            .append(Message::user(MessageContent::from_text("keep-me")))
            .await
            .unwrap();
        let _ = dangling
            .replace_after_compact(
                vec![Message::assistant(MessageContent::from_blocks(vec![
                    ContentBlock::ToolUse {
                        id: "tool-9".into(),
                        name: "Read".into(),
                        cache_control: None,
                        input: serde_json::json!({}),
                    },
                ]))],
                1,
            )
            .await
            .unwrap();
        drop(dangling);
        let repaired = SessionService::new()
            .open_path(dangle_path.clone(), "id-1", Path::new("/proj"), "model-x")
            .unwrap();
        assert!(repaired
            .snapshot()
            .await
            .unwrap()
            .repairs
            .iter()
            .any(|repair| repair.kind == SessionRepairKind::ToolPairing));
        repaired
            .append(Message::user(MessageContent::from_text("post-repair")))
            .await
            .unwrap();
        let repaired_lines: Vec<String> = std::fs::read_to_string(dangle_path)
            .unwrap()
            .lines()
            .map(|line| line.to_string())
            .collect();
        assert!(repaired_lines.len() >= 4);
        assert!(
            repaired_lines.iter().any(|line| line.contains("keep-me")),
            "pre-boundary history must survive the repair rewrite"
        );
        assert!(
            repaired_lines
                .iter()
                .any(|line| line.contains("compaction_boundary")),
            "boundary marker must survive the repair rewrite"
        );
    }

    #[tokio::test]
    async fn valid_tool_pairs_survive_repair() {
        let (path, session) = open_temp().await;
        session
            .append(Message::assistant(MessageContent::from_blocks(vec![
                ContentBlock::ToolUse {
                    id: "tool-1".into(),
                    name: "Read".into(),
                    cache_control: None,
                    input: serde_json::json!({}),
                },
            ])))
            .await
            .unwrap();
        session
            .append(Message::user(MessageContent::from_blocks(vec![
                ContentBlock::tool_result("tool-1".to_string(), "ok", false),
            ])))
            .await
            .unwrap();
        drop(session);
        let reopened = SessionService::new()
            .open_path(path, "id-1", Path::new("/proj"), "model-x")
            .unwrap();
        let snapshot = reopened.snapshot().await.unwrap();
        assert_eq!(snapshot.messages.len(), 2);
        assert!(!snapshot
            .repairs
            .iter()
            .any(|repair| repair.kind == SessionRepairKind::ToolPairing));
    }
}
