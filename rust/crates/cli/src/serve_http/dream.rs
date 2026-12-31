//! AutoDream — background memory consolidation ("dreaming") scheduler.
//!
//! Inspired by the AutoDream/Dream Memory system revealed in the Claude Code
//! source leak: when the user has been idle for a while and no work is
//! happening, the server quietly launches a headless "dream" run that walks
//! recent session transcripts, correlates fragments, distills reusable
//! knowledge into `.nonoclaw/memory/facts/`, and refreshes the session vector index —
//! so the next session starts with organized long-term memory.
//!
//! Trigger conditions (all must hold, checked every minute):
//!   1. No run in flight (no WS session peers, no pending permissions)
//!   2. Last user activity is older than `dreamIdleMinutes` (default 10)
//!   3. New session files exist since the last dream (or first run)
//!   4. Opt-in enabled via `dreamEnabled` in settings (default true)
//!
//! The dream itself is a normal REST run (same handler path as external
//! automation) with a fixed four-phase prompt, restricted to read + Memory
//! tools, low max_turns.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, SystemTime};

use tokio::sync::Mutex;

use super::connection::AppState;

/// Cross-process mutex for dream runs, scoped to one project directory.
///
/// `DreamState.dreaming` only guards within a single process; a CLI serve and
/// the desktop-embedded serve can both pass the idle window for the same
/// project and start parallel dreams. A per-project `flock` closes that gap:
/// the loser skips its round. Released on drop (or process exit).
struct DreamLock {
    _file: Option<std::fs::File>,
    path: Option<PathBuf>,
}

fn held_dream_locks() -> &'static StdMutex<HashSet<PathBuf>> {
    static HELD: OnceLock<StdMutex<HashSet<PathBuf>>> = OnceLock::new();
    HELD.get_or_init(|| StdMutex::new(HashSet::new()))
}

impl DreamLock {
    /// Try to acquire the per-project dream lock (non-blocking). Returns
    /// `None` means another process holds it or the lock could not be safely
    /// created. Dreaming must fail closed when its cross-process guard fails.
    fn try_acquire(cwd: &Path) -> Option<DreamLock> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let primary =
                nonoclaw_engine::session::project_dir(cwd).map(|dir| dir.join("last_dream.lock"));
            let mut path = primary.unwrap_or_else(|| cwd.join(".nonoclaw/last_dream.lock"));
            if held_dream_locks().lock().unwrap().contains(&path) {
                return None;
            }
            let file = match std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&path)
            {
                Ok(file) => file,
                Err(primary_error) => {
                    path = cwd.join(".nonoclaw/last_dream.lock");
                    if let Some(parent) = path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    match std::fs::OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(false)
                        .open(&path)
                    {
                        Ok(file) => file,
                        Err(error) => {
                            tracing::warn!(
                                path = %path.display(),
                                ?primary_error,
                                ?error,
                                "dream lock open failed"
                            );
                            return None;
                        }
                    }
                }
            };
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                tracing::debug!(path = %path.display(), "dream skipped: another process holds the dream lock");
                return None;
            }
            held_dream_locks().lock().unwrap().insert(path.clone());
            Some(DreamLock {
                _file: Some(file),
                path: Some(path),
            })
        }
        #[cfg(not(unix))]
        {
            // No flock on non-unix; single-serve assumption.
            let _ = cwd;
            Some(DreamLock {
                _file: None,
                path: None,
            })
        }
    }
}

impl Drop for DreamLock {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            held_dream_locks().lock().unwrap().remove(&path);
        }
    }
}

// ── Bench-validated fact loop (Skill-MAS S* selection) ────────────────────
//
// Orchestration facts change HOW the agent plans work; a regression in the
// smoke bench is objective evidence the new guidance hurts more than helps.
// After each dream that wrote facts we re-run the local terminal-bench smoke
// harness and compare pass rates:
//   rate ≥ history  → keep facts, record the new baseline
//   rate <  history → supersede the newest fact (roll back) and keep history
// Skipped entirely when the harness or python3 is missing — the loop is an
// enhancement, never a blocker for dreaming.

/// Where the smoke harness lives relative to the workspace root.
const BENCH_SMOKE_SCRIPT: &str = "bench/terminal-bench/run_local_smoke.py";
/// History file (per project dir) tracking the last accepted pass rate.
const BENCH_HISTORY_FILE: &str = "bench_history.json";

/// Latest line of the harness stdout: `=== N/M tasks passed ===`.
fn parse_pass_rate(stdout: &str) -> Option<f64> {
    for line in stdout.lines().rev() {
        let rest = line.trim().strip_prefix("===")?.trim();
        let rest = rest.trim_end_matches('=').trim();
        let rest = rest.strip_suffix("tasks passed")?.trim();
        let (n, m) = rest.split_once('/')?;
        let n: f64 = n.trim().parse().ok()?;
        let m: f64 = m.trim().parse().ok()?;
        if m > 0.0 {
            return Some(n / m);
        }
    }
    None
}

fn read_pass_rate(path: &Path) -> Option<f64> {
    let raw = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    v.get("pass_rate")?.as_f64()
}

fn write_pass_rate(path: &Path, rate: f64, rolled_back: bool) {
    let v = serde_json::json!({
        "pass_rate": rate,
        "updated_at": SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        "last_rollback": rolled_back,
    });
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, v.to_string());
}

/// Newest fact file (by mtime) in the project's facts dir.
fn newest_fact(facts_dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(facts_dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let mtime = entry.metadata().ok()?.modified().ok()?;
        if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
            best = Some((mtime, path));
        }
    }
    best.map(|(_, p)| p)
}

/// Locate the workspace root (the ancestor directory holding the bench
/// harness) for bench validation. `None` outside a NonoClaw checkout.
fn workspace_root_of(cwd: &Path) -> Option<PathBuf> {
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        if d.join(BENCH_SMOKE_SCRIPT).is_file() {
            return Some(d.to_path_buf());
        }
        dir = d.parent();
    }
    None
}

/// Run the smoke harness, returning its stdout (empty on spawn failure).
fn run_bench(workspace_root: &Path) -> Option<String> {
    let script = workspace_root.join(BENCH_SMOKE_SCRIPT);
    if !script.is_file() {
        tracing::debug!(script = %script.display(), "bench smoke harness missing, skip validation");
        return None;
    }
    let out = std::process::Command::new("python3")
        .arg(&script)
        .current_dir(workspace_root)
        .output();
    match out {
        Ok(out) => Some(String::from_utf8_lossy(&out.stdout).into_owned()),
        Err(e) => {
            tracing::debug!(error = %e, "bench harness failed to spawn, skip validation");
            None
        }
    }
}

/// Validate freshly written dream facts against the smoke bench. Runs at most
/// once per dream, never blocks the dream itself (all failures are soft).
fn bench_validate_facts(workspace_root: &Path, project_dir: &Path) {
    let Some(stdout) = run_bench(workspace_root) else {
        return;
    };
    let Some(rate) = parse_pass_rate(&stdout) else {
        tracing::debug!("bench harness produced no pass-rate line, skip validation");
        return;
    };
    let history_path = project_dir.join(BENCH_HISTORY_FILE);
    match read_pass_rate(&history_path) {
        None => {
            write_pass_rate(&history_path, rate, false);
            tracing::info!(pass_rate = rate, "bench baseline recorded");
        }
        Some(prev) => {
            if rate + f64::EPSILON >= prev {
                write_pass_rate(&history_path, rate, false);
                tracing::info!(
                    pass_rate = rate,
                    previous = prev,
                    "bench validated, facts kept"
                );
                return;
            }
            // Regression: roll back the newest fact.
            let facts_dir = project_dir.join(".nonoclaw/memory/facts");
            if let Some(fact) = newest_fact(&facts_dir) {
                let name = fact
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string();
                let rollback = format!("{}.rollback", name);
                let result = nonoclaw_tools::memory::supersede_fact_by_path(
                    &fact,
                    &rollback,
                    "bench regression: smoke pass rate dropped",
                );
                match result {
                    Ok(()) => {
                        tracing::warn!(fact = %name, previous = prev, now = rate, "bench regression — fact rolled back");
                        write_pass_rate(&history_path, prev, true);
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "bench rollback failed; recording regression anyway");
                        write_pass_rate(&history_path, rate, true);
                    }
                }
            } else {
                tracing::warn!(
                    previous = prev,
                    now = rate,
                    "bench regression but no fact to roll back"
                );
                write_pass_rate(&history_path, rate, true);
            }
        }
    }
}

/// Default idle threshold before a dream may start.
const DEFAULT_IDLE_MINUTES: u64 = 10;
/// How often the watcher loop re-evaluates trigger conditions.
const TICK: Duration = Duration::from_secs(60);
/// Turn cap for the dream run — it summarizes, it does not work. 32 was the
/// old cap; multi-window evidence (9-23 / 9-26 / 10-19 / 10-21 / 11-17)
/// showed turn_limit truncations with undiminished magnitude — completed
/// dreams were landing at 30-32 turns (zero headroom), and truncated ones
/// lost phase-4 writes. 48 restores a completion margin.
const DREAM_MAX_TURNS: u32 = 48;

/// How far back the reward brief looks for run_outcome labels (24h). Long
/// enough to always cover the gap between dreams; short enough to keep the
/// brief about recent behaviour.
const DREAM_BRIEF_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// Marker recording when the last dream ran; stored in the project state dir.
fn dream_marker_path(cwd: &Path) -> Option<PathBuf> {
    nonoclaw_engine::session::project_dir(cwd).map(|d| d.join("last_dream.json"))
}

/// Read the analyzed-sessions ledger from `last_dream.json`. Tolerates the
/// legacy `{ "finished_at": <secs> }` shape (no ledger → empty set) and any
/// parse failure (treated as "nothing analyzed yet").
fn read_analyzed_sessions(marker: &Path) -> std::collections::HashSet<String> {
    let Ok(text) = std::fs::read_to_string(marker) else {
        return Default::default();
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| {
            v.get("analyzed_sessions")
                .and_then(|s| s.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|id| id.as_str().map(str::to_owned))
                        .collect()
                })
        })
        .unwrap_or_default()
}

/// `finished_at` (unix secs) of the last completed dream, 0 when absent.
/// A `run_outcome` timestamped AFTER this belongs to a run appended to an
/// already-analyzed session — the increment the ledger must still surface.
fn read_dream_finished_at(marker: &Path) -> u64 {
    let Ok(text) = std::fs::read_to_string(marker) else {
        return 0;
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("finished_at").and_then(|s| s.as_u64()))
        .unwrap_or(0)
}

/// Stamp the marker, extending it into an analyzed-sessions ledger. The dream
/// prompt built from a brief that listed sessions S1..Sn should cause those
/// sessions to be skipped (or marked analyzed) by the NEXT brief — that is
/// what breaks the re-analysis loop where a truncated dream re-reads the same
/// worst-N board every idle window.
fn write_dream_marker(marker: &Path, analyzed_sessions: &[String]) {
    let finished_at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let payload = serde_json::json!({
        "finished_at": finished_at,
        "analyzed_sessions": analyzed_sessions,
    });
    let _ = std::fs::write(marker, payload.to_string());
}

/// Placeholder embedded in the dream prompt's phase-1 `ls -t` instruction. The
/// run dispatcher replaces it with the dream's own live transcript file name
/// (`<id>.jsonl`) once the session ID is known, so the dream can name-and-skip
/// the transcript it is currently writing instead of re-reading it as a past
/// session.
pub(super) const DREAM_OWN_SESSION_PLACEHOLDER: &str = "__DREAM_OWN_SESSION_ID__";

/// Replace the own-session placeholder with the dream's live transcript file
/// name, leaving the rest of the prompt untouched. Pure so it can be unit
/// tested without a live provider.
pub(super) fn inject_own_session_id(prompt: &str, session_id: &str) -> String {
    prompt.replace(
        DREAM_OWN_SESSION_PLACEHOLDER,
        &format!("{session_id}.jsonl"),
    )
}

/// Fixed dream prompt: four-phase REM consolidation. `reward_brief` is the
/// Level-1 RL signal summary (aggregates + pointers, never trajectory text)
/// that steers which fragments the dream reviews first.
#[cfg(test)]
pub(super) fn dream_prompt() -> String {
    dream_prompt_with_brief(None, None)
}

pub(super) fn dream_prompt_with_brief(
    reward_brief: Option<String>,
    sessions_dir: Option<&Path>,
) -> String {
    let brief = reward_brief.unwrap_or_default();
    let collection = if sessions_dir.is_some() {
        "直接用 Bash `ls -t` 定位会话目录中的 JSONL，跳过 dream tag 会话以及当前正在写入的 __DREAM_OWN_SESSION_ID__"
    } else {
        "仅通过 Memory session_search 检索历史，跳过 dream tag 会话及当前会话 __DREAM_OWN_SESSION_ID__，不要在文件系统查找会话日志"
    };
    let sessions_dir = sessions_dir
        .map(|dir| format!("会话目录：{}/\n", dir.display()))
        .unwrap_or_default();
    format!(
        "\
你正在执行 AutoDream 后台记忆整理（用户离线期间运行）。严格按四个阶段工作，全程只读 + 写记忆，不修改任何项目代码：\n\n\
{brief}\
{sessions_dir}\
1. 【碎片收集】优先检索 Reward 简报里列出的低 reward 轨迹（session_search 用其 detail 中的关键词：取消原因、错误信息）；再做常规收集：用 Memory session_search 检索最近的会话片段（多个关键词：最近的 bug、修复、决策、配置、用户反馈）。{collection}。\n\
2. 【关联分析】找出碎片之间的关联：重复出现的错误模式、前后因果（如旧配置问题和后续报错）、跨会话重复做的事。若简报里有失败/被打断的轨迹，做对比反思：检索同类任务的成功轨迹，高分 vs 低分逐段对照，定位第一个分歧点——是哪个编排决策（任务拆解方式、子代理/工具选择、步骤顺序）不同导致结果分岔。\n\
3. 【知识萃取·即写】只把【可复用、非显而易见】的知识提炼为结构化事实，且【每萃取一条立即用 Write 落盘一条，再分析下一条】——dream 随时可能被轮次截断，『全部析完再统一写』的批处理模式下一次截断就归零。每条事实：类型选 preference/convention/decision/architecture/bug，写法遵循 .nonoclaw/memory/facts 的 YAML frontmatter 格式，importance 1-5，用 Write 写入 .nonoclaw/memory/facts/<slug>.md（必须带 .nonoclaw/ 前缀，写到顶层 memory/ 的文件引擎不会加载）。supersede 旧事实、关闭 stale bead 这类纯记忆写操作也在分析到位的当场用 Edit 完成，绝不推迟或留委托。\n\
4. 【改进建议落盘】如果分析中产生了【需要对项目代码/配置做实质修改】的建议（bug 该修、模块该重构、常量该调整等——这类内容不属于 facts），用 Write 工具把它写成一条 bead：.nonoclaw/memory/beads/<uuid>.md，frontmatter 含 id（UUID）、title、status: todo、priority（1-7，影响面大取高）、created/updated（ISO-8601）、session（留空），正文写清楚建议内容、依据（引用来源会话/事实）、验收标准。已有近似 bead 则用 Edit 更新（改 updated 和正文），不要重复新建。没有实质建议就跳过本阶段。\n\
   特别地：若简报的【失败类别分布】里某一类别连续两个窗口出现且量级不降（如 truncation_mid_toolcall 反复出现），把它视为系统性问题——为此类别写一条专项 bead（含该类别近几个窗口的计数趋势），并考虑提案参数修正（max_turns、compact 阈值、观测 cap 等调整建议写在 bead 里，人批准后才改）。\n\n\
纪律：\\
- 不要重复已有事实：先 Grep .nonoclaw/memory/facts/ 确认；如有近似事实，用 supersedes 取代而不是新增。\n\
- 通用性门槛：每条事实写之前自检——换个任务/换个项目这条还成立吗？只写通用原则，不写任务特定 trick（如「X 文件要改 Y 行」）。不成立的信息留在总结输出里，不写入 facts。\n\
- 编排经验也是知识：如果失败/成功的根因在编排层（任务拆得太碎/太粗、该 fan-out 却串行、子代理轮次不够、验证步骤缺失/冗余），把它提炼为 convention/decision 类事实（如「多文件重构类任务先 fan-out 只读探查再汇总修改」），供未来同类任务的编排参考。\n\
- 技能/系统提示演化（AutoGenesis 式提案）：如果发现【同一类指令反复出错】且根因是技能说明或系统提示缺口，可以提案修改 .nonoclaw/skills/ 下的技能文件或 .nonoclaw/APPEND_SYSTEM.md ——但必须写到【影子文件】：<原文件名>.shadow（如 skills/foo.md → skills/foo.md.shadow），绝不直接改活文件。影子会在下次 dream 后经结果门禁评估：通过则转正（旧版本自动快照可回滚），不通过则丢弃。没有把握就不提案。\n\
- reward 标签（run_outcome 条目）本身是数据不是知识——萃取的是轨迹里【导致成功/失败的做法】。\n\
- 单次 dream 最多产出 3 条事实，宁缺毋滥；没有值得萃取的就一个都不写\n\
- 事件类/一次性信息不要写成事实\n\
- 完成后输出一行总结：检查了几个片段、萃取了几条事实（或为何不萃取）\n\
"
    )
}

/// The existing session schema is the single source of truth for machine tags.
/// Avoid substring checks that depend on incidental JSON whitespace or key order.
fn is_machine_session(raw: &str) -> bool {
    raw.lines().any(|line| {
        serde_json::from_str::<nonoclaw_engine::session::SessionEntry>(line).is_ok_and(|entry| {
            matches!(
                entry,
                nonoclaw_engine::session::SessionEntry::Tag { ref tag }
                    if tag == nonoclaw_engine::session::DREAM_SESSION_TAG
                        || tag == nonoclaw_engine::session::BENCH_SMOKE_SESSION_TAG
            )
        })
    })
}

/// Coarse fingerprint of the session directory: (count, latest mtime).
/// Dream transcripts are excluded so a dream cannot trigger its successor.
fn session_fingerprint(dir: &Path) -> Option<(usize, SystemTime)> {
    let mut count = 0usize;
    let mut latest: Option<SystemTime> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        if entry.path().extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let is_dream =
            std::fs::read_to_string(entry.path()).is_ok_and(|raw| is_machine_session(&raw));
        if is_dream {
            continue;
        }
        count += 1;
        if let Ok(meta) = entry.metadata() {
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            latest = Some(match latest {
                Some(cur) if cur >= mtime => cur,
                _ => mtime,
            });
        }
    }
    latest.map(|l| (count, l))
}

/// One parsed `run_outcome` metadata line from a session JSONL.
#[derive(Debug, Clone)]
struct OutcomeSummary {
    session_id: String,
    /// Kept for log/debug fidelity even though the brief aggregates by session.
    #[allow(dead_code)]
    run_id: String,
    status: String,
    reward: f64,
    turns: u64,
    detail: String,
    /// Unix secs when the outcome was appended (0 for legacy entries written
    /// before the field existed — treated as "older than any dream").
    ts: u64,
    /// Cumulative input tokens for the run (0 for legacy/no-result runs).
    input_tokens: u64,
    /// Cumulative prompt-cache READ hits.
    cache_read_tokens: u64,
    /// Cumulative prompt-cache WRITES.
    cache_creation_tokens: u64,
    /// Provider wire dialect label ("anthropic" | "openai" | "responses" |
    /// "gemini"; "" for legacy rows written before the field existed).
    /// Anthropic `input_tokens` EXCLUDES cache siblings; OpenAI-style
    /// dialects embed cached tokens inside `prompt_tokens` — the
    /// cache-hit denominator differs accordingly.
    api_format: String,
}

/// Denominator for the per-run cache-hit ratio, in tokens.
///
/// Dialect semantics (see PR #40 / `Usage::effective_prompt_tokens`):
/// - Anthropic: `input_tokens` excludes the cache siblings, so the full
///   prompt is input + cache_read + cache_creation.
/// - OpenAI-style (`prompt_tokens`): cached tokens are already inside the
///   reported input; adding siblings would double-count.
/// - Legacy rows (empty label, written before the field existed) fall back
///   to the counter-shape heuristic: siblings > input implies Anthropic.
fn cache_denominator(
    input_tokens: u64,
    cache_read: u64,
    cache_creation: u64,
    api_format: &str,
) -> u64 {
    let siblings = cache_read.saturating_add(cache_creation);
    let anthropic = match api_format {
        "anthropic" => true,
        "openai" | "responses" | "gemini" => false,
        // Legacy heuristic (rows written before the label existed): only
        // the Anthropic dialect can report cache siblings exceeding the
        // uncached input.
        _ => siblings > input_tokens,
    };
    if anthropic {
        input_tokens.saturating_add(siblings)
    } else {
        input_tokens
    }
}

/// Truncate a run-outcome `detail` for the dream brief, but never cut the
/// trailing `[jev: …]` annotation — the brief relies on it to tell real
/// failure trajectories from noise. Only the prose prefix is trimmed; the
/// annotation is always preserved in full.
fn truncate_keeping_jev_annotation(detail: &str) -> String {
    const PROSE_BUDGET: usize = 80;
    match detail.find(" [jev:") {
        Some(idx) => {
            let prefix = &detail[..idx];
            let trimmed: String = prefix.chars().take(PROSE_BUDGET).collect();
            let ellipsis = if trimmed.chars().count() < prefix.chars().count() {
                "…"
            } else {
                ""
            };
            format!("{trimmed}{ellipsis}{}", &detail[idx..])
        }
        None => detail.chars().take(PROSE_BUDGET).collect(),
    }
}

/// Scan session files for `run_outcome` entries (Level-1 RL labels) newer
/// than `since`, skipping dream-tagged sessions (a dream's own outcome would
/// inflate the brief). Returns outcomes sorted by reward ascending — the
/// lowest-reward trajectories first, since those deserve the deepest review.
fn scan_run_outcomes(dir: &Path, since: SystemTime) -> Vec<OutcomeSummary> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).ok().into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let file_mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        // Window membership is decided per entry by the run_outcome's own
        // `ts`, not by file mtime: a compaction rewrite or a restored backup
        // can leave a file's mtime older than `since` while it holds fresh
        // entries (mtime-sliced windows made those permanently invisible).
        // Entries with no ts (legacy rows) fall back to the file mtime.
        let since_secs = since
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let file_mtime_secs = file_mtime
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let session_id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        // Only real user work contributes reward signals; dream and bench-smoke
        // transcripts must not create a self-referential feedback loop.
        if is_machine_session(&text) {
            continue;
        }
        for line in text.lines() {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            if value.get("kind").and_then(|k| k.as_str()) != Some("run_outcome") {
                continue;
            }
            // Per-entry window filter: the entry's own ts is authoritative;
            // ts==0 (legacy rows without the field) falls back to file mtime.
            let entry_ts = value.get("ts").and_then(|v| v.as_u64()).unwrap_or(0);
            let effective_ts = if entry_ts > 0 {
                entry_ts
            } else {
                file_mtime_secs
            };
            if effective_ts < since_secs {
                continue;
            }
            out.push(OutcomeSummary {
                session_id: session_id.clone(),
                run_id: value
                    .get("run_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                status: value
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string(),
                reward: value.get("reward").and_then(|v| v.as_f64()).unwrap_or(0.0),
                turns: value.get("turns").and_then(|v| v.as_u64()).unwrap_or(0),
                detail: truncate_keeping_jev_annotation(
                    value.get("detail").and_then(|v| v.as_str()).unwrap_or(""),
                ),
                ts: value.get("ts").and_then(|v| v.as_u64()).unwrap_or(0),
                input_tokens: value
                    .get("input_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                cache_read_tokens: value
                    .get("cache_read_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                cache_creation_tokens: value
                    .get("cache_creation_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                api_format: value
                    .get("api_format")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    // Zero-turn non-done outcomes are noise, not failure trajectories: an
    // aborted-at-start run (user resend, transient provider 500) has no
    // decisions to review, yet its -1.0 reward monopolizes the worst-N board
    // (see fact: reward-brief-zero-turn-outcome-noise). Filter before ranking.
    out.retain(|o| o.status == "done" || o.turns > 0);
    out.sort_by(|a, b| {
        a.reward
            .partial_cmp(&b.reward)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    out
}

/// Per-session aggregate of run outcomes — the "task" analogue of the
/// Skill-MAS rollout distribution: difficulty = negated mean reward (how
/// badly this session's runs fared), uncertainty = std of rewards (how
/// inconsistently it fared). A single-run session has zero uncertainty and
/// is ranked by difficulty alone; a session with mixed done/cancelled/error
/// outcomes is volatile even if its mean is acceptable.
#[derive(Debug, Clone)]
struct SessionStats {
    session_id: String,
    runs: usize,
    mean: f64,
    std: f64,
    /// Status + detail of the lowest-reward run (the review entry point).
    worst_status: String,
    worst_detail: String,
    /// (û + d̂) / 2 after min–max normalization across sessions.
    priority: f64,
}

const MAX_REVIEW_SESSIONS: usize = 4;

fn aggregate_sessions(outcomes: &[OutcomeSummary]) -> Vec<SessionStats> {
    // Group by session, preserving insertion order of first appearance.
    let mut order: Vec<String> = Vec::new();
    let mut grouped: std::collections::HashMap<String, Vec<&OutcomeSummary>> =
        std::collections::HashMap::new();
    for o in outcomes {
        if !grouped.contains_key(&o.session_id) {
            order.push(o.session_id.clone());
        }
        grouped.entry(o.session_id.clone()).or_default().push(o);
    }

    let mut sessions: Vec<SessionStats> = order
        .into_iter()
        .filter_map(|id| {
            let runs = grouped.remove(&id)?;
            let n = runs.len() as f64;
            let mean = runs.iter().map(|r| r.reward).sum::<f64>() / n;
            let var = runs.iter().map(|r| (r.reward - mean).powi(2)).sum::<f64>() / n;
            let worst = runs.iter().min_by(|a, b| {
                a.reward
                    .partial_cmp(&b.reward)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })?;
            Some(SessionStats {
                session_id: id,
                runs: runs.len(),
                mean,
                std: var.sqrt(),
                worst_status: worst.status.clone(),
                worst_detail: worst.detail.clone(),
                priority: 0.0,
            })
        })
        .collect();

    // Min–max normalize uncertainty and difficulty across sessions, then
    // blend into a unified priority (Skill-MAS §3.3.1). Ties (max==min)
    // normalize to 0.5 so neither axis dominates artificially.
    let norm = |vals: &[f64], v: f64| -> f64 {
        let min = vals.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = vals.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        if max > min {
            (v - min) / (max - min)
        } else {
            0.5
        }
    };
    let stds: Vec<f64> = sessions.iter().map(|s| s.std).collect();
    let diffs: Vec<f64> = sessions.iter().map(|s| -s.mean).collect();
    for s in &mut sessions {
        let û = norm(&stds, s.std);
        let d̂ = norm(&diffs, -s.mean);
        s.priority = (û + d̂) / 2.0;
    }

    sessions.sort_by(|a, b| {
        b.priority
            .partial_cmp(&a.priority)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.mean
                    .partial_cmp(&b.mean)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    sessions
}

/// Elbow truncation over a descending-sorted priority curve (Skill-MAS
/// §3.3.1): first-order differences δⱼ = pⱼ − pⱼ₊₁, elbow at the maximum
/// absolute second-order difference; select the top j* sessions. Fewer than
/// 3 sessions give no second-order signal — take all (bounded by the cap).
fn elbow_select(priorities_desc: &[f64]) -> usize {
    let n = priorities_desc.len().min(MAX_REVIEW_SESSIONS);
    if n < 3 {
        return n;
    }
    let deltas: Vec<f64> = (0..n - 1)
        .map(|j| priorities_desc[j] - priorities_desc[j + 1])
        .collect();
    let mut best_j = n; // fallback: keep everything
    let mut best = 1e-12; // curvature must be non-trivial to count as an elbow
    for j in 0..deltas.len() - 1 {
        let curvature = (deltas[j] - deltas[j + 1]).abs();
        if curvature > best {
            best = curvature;
            best_j = j + 1;
        }
    }
    best_j.clamp(1, n)
}

/// AutoGenesis-style headroom gate (adaptive triggering): a dream is only
/// worth its tokens when at least one recent outcome shows unexploited
/// learning signal — a non-`done` status or a sub-perfect reward. All-clean
/// windows (every run done at full reward) are skipped: near-saturated
/// behaviour yields no reflection material, so we save the budget.
fn has_headroom(outcomes: &[OutcomeSummary]) -> bool {
    outcomes
        .iter()
        .any(|o| o.status != "done" || o.reward < 1.0)
}

/// Build the reward brief injected into the dream prompt. Skill-MAS-style:
/// aggregate outcomes per session into (uncertainty, difficulty), rank by a
/// blended priority, elbow-truncate to the most informative subset, and
/// instruct contrastive (high-vs-low trajectory) reflection.
#[cfg(test)]
fn reward_brief(dir: &Path, since: SystemTime) -> String {
    reward_brief_with_ledger(dir, since, &Default::default(), 0).0
}

/// Brief variant honouring the analyzed-sessions ledger: sessions already
/// covered by a completed dream are excluded from the review board (their
/// aggregates still count toward the done/cancelled/error tally so the
/// "nothing new" signal stays honest).
///
/// Ledger granularity is per-run, not per-session: an outcome stamped AFTER
/// `last_finished_at` (the previous dream's completion time) belongs to a
/// run appended to an already-analyzed session, and is surfaced again so
/// its trajectory is not silently lost. Legacy outcomes without a `ts`
/// (parsed as 0) count as pre-dream and stay excluded.
///
/// Returns the brief text plus the FULL session ids it presents for review —
/// the caller stamps these into the ledger when the dream completes so the
/// next brief skips them.
fn reward_brief_with_ledger(
    dir: &Path,
    since: SystemTime,
    analyzed: &std::collections::HashSet<String>,
    last_finished_at: u64,
) -> (String, Vec<String>) {
    let all = scan_run_outcomes(dir, since);
    let outcomes: Vec<_> = all
        .iter()
        .filter(|o| !analyzed.contains(&o.session_id) || o.ts > last_finished_at)
        .cloned()
        .collect();
    if outcomes.is_empty() {
        let analyzed_count = all
            .iter()
            .map(|o| o.session_id.clone())
            .collect::<std::collections::HashSet<_>>()
            .len();
        if analyzed_count > 0 {
            return (
                format!(
                    "【Reward 简报】窗口内 {analyzed_count} 个 session 的轨迹均已被此前 dream 完整分析（台账已记录），无增量。快速扫描是否有遗漏的跨会话模式即可结束，不需要重新复盘。"
                ),
                Vec::new(),
            );
        }
        return (
            "【Reward 简报】上次 dream 以来没有带 reward 标签的新轨迹（旧 session 可能无标签），按常规四阶段整理。"
                .to_string(),
            Vec::new(),
        );
    }
    let done = all.iter().filter(|o| o.status == "done").count();
    let cancelled = all.iter().filter(|o| o.status == "cancelled").count();
    let error = all.iter().filter(|o| o.status == "error").count();
    // Failure-mode distribution (bead reward-feedback-loop-closure, layer 1):
    // aggregate by category so drift (e.g. truncation suddenly doubling) is
    // visible in every dream, not only when a human reviews raw JSONL.
    let mut categories: std::collections::BTreeMap<&str, usize> = Default::default();
    for o in outcomes.iter() {
        if o.turns == 0 && o.status != "done" {
            continue; // known noise: 0-turn cancelled/error runs
        }
        *categories
            .entry(nonoclaw_engine::session::failure_category(
                &o.status, &o.detail,
            ))
            .or_default() += 1;
    }
    let non_completed: usize = categories
        .iter()
        .filter(|(k, _)| **k != "completed")
        .map(|(_, v)| *v)
        .sum();
    let sessions = aggregate_sessions(&outcomes);
    let mut brief = format!(
        "【Reward 简报】上次 dream 以来 run 结局：done × {done}，cancelled × {cancelled}，error × {error}（{} 个 session）。\n",
        sessions.len()
    );
    if non_completed > 0 {
        let dist = categories
            .iter()
            .filter(|(k, _)| **k != "completed")
            .map(|(k, v)| format!("{k} × {v}"))
            .collect::<Vec<_>>()
            .join("，");
        brief.push_str(&format!("失败类别分布：{dist}。\n"));
    }
    let failed: Vec<&SessionStats> = sessions.iter().filter(|s| s.mean < 1.0).collect();
    if !failed.is_empty() {
        let priorities: Vec<f64> = sessions.iter().map(|s| s.priority).collect();
        let selected = elbow_select(&priorities);
        brief.push_str(&format!(
            "重点复盘（优先级 = 不稳定度×难度，elbow 截断选前 {selected} 个）：\n"
        ));
        for s in sessions.iter().take(selected) {
            brief.push_str(&format!(
                "- session {}（{} runs，均分 {:.2}，波动 {:.2}，最差 {}）：{}\n",
                s.session_id.chars().take(8).collect::<String>(),
                s.runs,
                s.mean,
                s.std,
                s.worst_status,
                s.worst_detail
            ));
        }
        brief.push_str(
            "对比反思：对每个 session，用 session_search 检索同类任务的成功轨迹，高分 vs 低分对照，定位第一个分歧点（哪个编排决策不同导致了结果分岔）。\n",
        );
    } else {
        brief.push_str("全部成功。萃取最近成功轨迹的工具使用与编排模式（怎么做对的）。\n");
    }
    // Cache-hit triage (Manus treats KV-cache hit rate as the #1 metric):
    // surface runs whose prompt-cache read rate is low. Runs without usage
    // data (legacy JSONL, cancelled/error with no result) are skipped —
    // a missing numerator/denominator is not a low hit rate.
    let mut input_total: u64 = 0;
    let mut cache_read_total: u64 = 0;
    let mut low_hit_runs: Vec<String> = Vec::new();
    for outcome in outcomes.iter() {
        if outcome.input_tokens == 0 {
            continue;
        }
        // Dialect-exact denominator via the persisted `api_format` label;
        // legacy rows (no label) keep the counter-shape heuristic.
        // Without the label, an Anthropic run with MIDDLING hit rates
        // (siblings < input, e.g. read=40k < input=50k) was classified as
        // OpenAI-style, its denominator shrank to the uncached input alone,
        // and genuinely low-hit runs escaped the triage list.
        let denominator = cache_denominator(
            outcome.input_tokens,
            outcome.cache_read_tokens,
            outcome.cache_creation_tokens,
            &outcome.api_format,
        );
        input_total += denominator;
        cache_read_total += outcome.cache_read_tokens;
        if (outcome.cache_read_tokens as f64) < 0.6 * denominator as f64 {
            low_hit_runs.push(format!(
                "session {} run {}（{}/{}，{:.0}%）",
                outcome.session_id.chars().take(8).collect::<String>(),
                outcome.run_id.chars().take(8).collect::<String>(),
                outcome.cache_read_tokens,
                denominator,
                100.0 * outcome.cache_read_tokens as f64 / denominator as f64,
            ));
        }
    }
    if input_total > 0 {
        let overall = 100.0 * cache_read_total as f64 / input_total as f64;
        brief.push_str(&format!(
            "\n【Cache 简报】窗口内整体 prompt-cache 读命中率 {overall:.0}%。"
        ));
        if low_hit_runs.is_empty() {
            brief.push_str("无低命中 run。\n");
        } else {
            brief.push_str(&format!(
                "低于 60% 的 run（可能成因：tools 变动 / Block2 漂移 / 跨 run 冷启动）：\n{}\n",
                low_hit_runs
                    .iter()
                    .take(5)
                    .map(|line| format!("- {line}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
    }
    // Cap the brief so it cannot grow unboundedly with session count.
    (
        brief.chars().take(900).collect(),
        sessions.iter().map(|s| s.session_id.clone()).collect(),
    )
}

#[derive(Default)]
struct DreamState {
    /// Fingerprint at the moment the last dream finished.
    last_fingerprint: Option<(usize, SystemTime)>,
    /// True while a dream run is in flight (prevents re-entry).
    dreaming: bool,
    /// Consecutive MaxTurns-truncated dreams for the current fingerprint
    /// window. Reset on completion or fingerprint change.
    truncation_count: u32,
}

/// Spawn the idle watcher. `last_activity` is updated by every inbound
/// client message (WS + REST entrypoints touch it via `touch_activity`).
pub(super) fn spawn_dream_scheduler(state: Arc<AppState>, last_activity: Arc<Mutex<SystemTime>>) {
    tokio::spawn(async move {
        let mut dream = DreamState::default();
        let mut project_generation = None;
        // Startup grace period: never dream in the first interval.
        tokio::time::sleep(TICK).await;
        tracing::info!("dream scheduler watching for idle");
        loop {
            tokio::time::sleep(TICK).await;
            let project = state.project();
            if project_generation != Some(project.generation()) {
                project_generation = Some(project.generation());
                dream = DreamState::default();
                tracing::debug!(
                    generation = project.generation(),
                    dir = %project.cwd().display(),
                    "dream scheduler rebound to project"
                );
            }
            let settings = project.config().settings();
            if !settings.dream_enabled.unwrap_or(true) {
                continue;
            }
            let idle_minutes = settings.dream_idle_minutes.unwrap_or(DEFAULT_IDLE_MINUTES);
            let cwd = project.cwd().to_path_buf();
            if dream.dreaming {
                continue;
            }
            // Condition 1: idle long enough.
            let idle_for = last_activity.lock().await.elapsed().unwrap_or_default();
            if idle_for < Duration::from_secs(idle_minutes * 60) {
                continue;
            }
            // Condition 2: no active run or auxiliary work. SessionHub is
            // authoritative across WS, REST, and AutoDream entry points.
            if state.session_hub.has_active_runs().await
                || !state.pending_permissions.lock().await.is_empty()
                || !state.pending_questions.lock().await.is_empty()
                || state
                    .background_registry
                    .lock()
                    .map(|r| r.list_tasks().iter().any(|t| !t.status.is_terminal()))
                    .unwrap_or(false)
            {
                continue;
            }
            // Condition 3: fresh session material since the last dream.
            let Some(sessions_dir) = nonoclaw_engine::session::home_root().map(|r| {
                r.join("projects")
                    .join(
                        cwd.to_string_lossy()
                            .trim_start_matches('/')
                            .replace('/', "-"),
                    )
                    .join("sessions")
            }) else {
                continue;
            };
            let Some(fp) = session_fingerprint(&sessions_dir) else {
                continue;
            };
            if dream.last_fingerprint == Some(fp) {
                continue;
            }
            // Condition 4 (AutoGenesis adaptive trigger): skip windows where
            // every outcome is clean — nothing to learn from.
            let since = dream
                .last_fingerprint
                .map(|(_, t)| t)
                .unwrap_or(SystemTime::UNIX_EPOCH);
            let fresh = scan_run_outcomes(&sessions_dir, since);
            if !fresh.is_empty() && !has_headroom(&fresh) {
                dream.last_fingerprint = Some(fp);
                tracing::debug!("dream skipped: no headroom (all outcomes clean)");
                continue;
            }

            // All conditions hold — dream. First take the per-project
            // cross-process lock so a second serve (CLI vs desktop) on the
            // same project cannot start a parallel dream; skip this round if
            // another process already holds it.
            let Some(_lock) = DreamLock::try_acquire(&cwd) else {
                continue;
            };
            dream.dreaming = true;
            let state2 = Arc::clone(&state);
            let truncations = dream.truncation_count;
            let (outcome, listed_sessions) =
                run_dream(state2, Arc::clone(&project), truncations).await;
            // A project replacement can publish immediately after the run's
            // lease ends. Do not apply old-project post-processing after that
            // boundary; the next tick starts with a fresh DreamState.
            let latest_project = state.project();
            if latest_project.generation() != project.generation() {
                project_generation = Some(latest_project.generation());
                dream = DreamState::default();
                continue;
            }
            let ok = outcome != DreamOutcome::Failed;
            // Refresh the session index (Layer 3) with anything new, then
            // stamp the fingerprint regardless of success so a failing
            // dream does not hot-loop.
            {
                let cwd2 = cwd.clone();
                let dir = sessions_dir.clone();
                std::thread::spawn(move || {
                    let index = nonoclaw_tools::session_index::build_index(&cwd2, &dir);
                    tracing::debug!(
                        chunks = index.chunks.len(),
                        "post-dream session index refreshed"
                    );
                });
            }
            // Ledger write-back: only a Completed dream marks its listed
            // sessions as analyzed. Truncated dreams keep the ledger
            // untouched so the increment is retried, but the backoff below
            // prevents the retry from hot-looping.
            if let Some(marker) = dream_marker_path(&cwd) {
                let mut analyzed = read_analyzed_sessions(&marker);
                if outcome == DreamOutcome::Completed {
                    analyzed.extend(listed_sessions.iter().cloned());
                }
                write_dream_marker(&marker, &analyzed.into_iter().collect::<Vec<_>>());
            }
            // Bench-validated fact loop: the dream may have written
            // orchestration facts — verify they did not regress the smoke
            // bench, roll back the newest fact if they did. Runs on this
            // watcher thread (idle anyway); all failures are soft.
            if ok {
                if let (Some(project), Some(workspace)) = (
                    nonoclaw_engine::session::project_dir(&cwd),
                    workspace_root_of(&cwd),
                ) {
                    bench_validate_facts(&workspace, &project);
                }
            }
            // AutoGenesis SEPL commit gate: the dream may have staged shadow
            // proposals (skills / APPEND_SYSTEM.md). Commit them only when
            // the freshest outcome clears the default gate; reject discards.
            if ok {
                evolution_commit_gate(&cwd, &sessions_dir);
            }
            // Fingerprint policy by outcome:
            // - Completed/Failed → stamp (finished, or avoid hot-looping).
            // - Truncated (MaxTurns) → do NOT stamp so the next idle window
            //   re-triggers with a "already analyzed N times" dedup brief;
            //   the ledger guarantees the re-trigger only sees the increment.
            //   After 3 consecutive truncations force-stamp to break the loop
            //   (prose dedup hints have repeatedly failed to prevent re-
            //   analysis — see fact: dream-dedup-brief-ineffective).
            match outcome {
                DreamOutcome::Truncated if dream.truncation_count < 2 => {
                    dream.truncation_count += 1;
                    tracing::warn!(
                        count = dream.truncation_count,
                        "dream truncated at max turns; will re-trigger with ledger-filtered brief"
                    );
                }
                _ => {
                    dream.last_fingerprint = session_fingerprint(&sessions_dir).or(Some(fp));
                    dream.truncation_count = 0;
                }
            }
            dream.dreaming = false;
            // Phase-5 suggestions: normalize any beads the dream wrote so
            // they parse cleanly and surface in the next session's context.
            {
                let fixed = normalize_dream_beads(&cwd);
                if fixed > 0 {
                    tracing::info!(fixed, "dream suggestion beads normalized");
                }
                let pending = nonoclaw_tools::memory::load_beads(&cwd)
                    .into_iter()
                    .filter(|b| {
                        b.priority >= 5 && b.status != nonoclaw_tools::memory::BeadStatus::Done
                    })
                    .count();
                if pending > 0 {
                    tracing::info!(pending, "high-priority dream suggestion beads pending");
                }
            }
            if ok {
                tracing::info!("dream run finished");
            }
        }
    });
}

/// Launch the dream as a REST run via the same handler path used by external
/// automation (in-process — no HTTP self-call).
/// Post-dream bead hygiene: the dream (an LLM run) writes beads by hand, so
/// normalize anything it got wrong — clamp priority to 1-7, default status to
/// todo, log what landed so the operator sees actionable suggestions arrived.
/// Soft-fail: a broken bead file is left for human inspection, not deleted.
fn normalize_dream_beads(cwd: &Path) -> usize {
    use nonoclaw_tools::memory::{load_beads, Bead, BeadStatus};
    let beads = load_beads(cwd);
    let mut changed = 0usize;
    for bead in &beads {
        // load_beads already parsed these; only clamp what is out of range.
        let clamped = bead.priority.min(7);
        if clamped != bead.priority {
            let mut b = bead.clone();
            b.priority = clamped;
            if b.save(cwd).is_ok() {
                changed += 1;
            }
        }
    }
    // Beads with unparsable frontmatter (e.g. a hallucinated status value)
    // are invisible to load_beads — repair them by hand: rewrite status.
    let dir = cwd.join(".nonoclaw/memory/beads");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            if Bead::from_file(&path).is_none() && raw.contains("status:") {
                // Substitute an unknown status with todo, keep everything else.
                let fixed = fix_bead_status(&raw);
                if let Some(fixed) = fixed {
                    if std::fs::write(&path, fixed).is_ok() {
                        changed += 1;
                        tracing::warn!(path = %path.display(), "repaired dream bead status");
                    }
                }
            }
        }
    }
    let _ = BeadStatus::Todo; // keep import when no repair path triggers
    changed
}

/// Rewrite an invalid `status:` value in bead frontmatter to `todo`, and
/// clamp an out-of-range `priority:` to 1-7 (dreams may hallucinate either).
fn fix_bead_status(raw: &str) -> Option<String> {
    let valid = ["todo", "in_progress", "blocked", "done"];
    let mut out = String::with_capacity(raw.len());
    let mut fixed = false;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("status:") {
            let val = rest.trim();
            if !valid.contains(&val) {
                out.push_str("status: todo");
                fixed = true;
            } else {
                out.push_str(line);
            }
            out.push('\n');
        } else if let Some(rest) = line.strip_prefix("priority:") {
            let val: u8 = rest.trim().parse().unwrap_or(5);
            if val > 7 {
                out.push_str("priority: 7");
                fixed = true;
            } else {
                out.push_str(line);
            }
            out.push('\n');
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if fixed {
        Some(out)
    } else {
        None
    }
}

/// Terminal outcome of a dream run, derived from the final `done` frame's
/// `finish` label. Drives the scheduler's fingerprint policy:
/// - `Completed` → stamp (analysis finished).
/// - `Truncated` → do NOT stamp (allow re-trigger next idle window); the
///   brief carries a "already analyzed N times" dedup marker.
/// - `Failed` → stamp (avoid hot-looping on a broken dream pipeline).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DreamOutcome {
    Completed,
    Truncated,
    Failed,
}

/// Inject a dedup marker into the brief when the same fingerprint window has
/// already been (partially) analyzed N times, so the re-triggered dream does
/// not repeat phase-1 collection verbatim.
fn truncation_marker(n: u32) -> String {
    if n == 0 {
        String::new()
    } else {
        format!(
            "【重触发提示】这批会话已被截断的 dream 分析过 {n} 次。阶段 1 只需检索上次未覆盖的增量（用 `ls -t` 定位最新文件），不要重复已完成的碎片收集。\n"
        )
    }
}

fn dream_frame_outcome(line: &str) -> Option<DreamOutcome> {
    let value = serde_json::from_str::<serde_json::Value>(line).ok()?;
    match value.get("type").and_then(|kind| kind.as_str()) {
        Some("done") => Some(
            match value.get("finish").and_then(|finish| finish.as_str()) {
                Some("completed") => DreamOutcome::Completed,
                Some("max_turns" | "budget_exceeded" | "context_limit") => DreamOutcome::Truncated,
                _ => DreamOutcome::Failed,
            },
        ),
        Some("error") => Some(DreamOutcome::Failed),
        _ => None,
    }
}

async fn run_dream(
    state: Arc<AppState>,
    project: Arc<super::project_context::ProjectContext>,
    truncation_count: u32,
) -> (DreamOutcome, Vec<String>) {
    let model = state.active_model.lock().await.clone();
    let cwd = project.cwd();
    // Reward-guided brief: aggregate Level-1 RL labels since the last dream
    // so the dream reviews the worst trajectories first. Falls back to the
    // plain prompt when the sessions dir is unavailable.
    let sessions = nonoclaw_engine::session::home_root()
        .map(|root| {
            let sessions_dir = root
                .join("projects")
                .join(
                    cwd.to_string_lossy()
                        .trim_start_matches('/')
                        .replace('/', "-"),
                )
                .join("sessions");
            let since = SystemTime::now() - DREAM_BRIEF_WINDOW;
            let (analyzed, last_finished_at) = dream_marker_path(cwd)
                .map(|m| (read_analyzed_sessions(&m), read_dream_finished_at(&m)))
                .unwrap_or_default();
            let (text, listed) =
                reward_brief_with_ledger(&sessions_dir, since, &analyzed, last_finished_at);
            (
                format!("{}{}", truncation_marker(truncation_count), text),
                listed,
                (!nonoclaw_tools::vm::backend::vm_mode_for(cwd)).then_some(sessions_dir),
            )
        })
        .unwrap_or_default();
    let (brief, listed_sessions, sessions_dir) = sessions;
    let req = super::run_api::RunRequest {
        prompt: dream_prompt_with_brief(
            if brief.is_empty() { None } else { Some(brief) },
            sessions_dir.as_deref(),
        ),
        session_id: None,
        model: Some(model),
        max_turns: Some(DREAM_MAX_TURNS),
        reasoning_effort: None,
        append_system_prompt: None,
        arguments: None,
        // Read-mostly autonomy: the dream writes facts via the Write tool,
        // which `auto` permits after the standard edit gate.
        permission_mode: Some("auto".into()),
        dream: true,
    };
    // Drive the NDJSON stream to completion; we only care that it finishes.
    let resp =
        match super::run_api::run_handler_for_dream(Arc::clone(&state), req, project.generation())
            .await
        {
            Ok(resp) => resp,
            Err(e) => {
                tracing::warn!(error = %e, "dream run failed to start");
                return (DreamOutcome::Failed, listed_sessions);
            }
        };
    let status = resp.status();
    if !status.is_success() {
        tracing::warn!(%status, "dream run was rejected before streaming");
        return (DreamOutcome::Failed, listed_sessions);
    }
    tracing::info!(%status, "dream run started");
    // Consume the body so the run actually executes to completion: collect
    // via into_data_stream (the same stream type run_api built it from).
    let mut stream = resp.into_body().into_data_stream();
    let mut terminal_outcome = None;
    let mut stream_failed = false;
    use futures::StreamExt;
    let mut buf = String::new();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(_) => {
                tracing::warn!("dream run stream error");
                stream_failed = true;
                break;
            }
        };
        buf.push_str(&String::from_utf8_lossy(&chunk));
        // Keep only the trailing partial line; completed NDJSON lines are
        // parsed structurally so an event payload containing `\"type\":\"done\"`
        // cannot be mistaken for the terminal frame.
        while let Some(pos) = buf.find('\n') {
            let line: String = buf.drain(..=pos).collect();
            if let Some(outcome) = dream_frame_outcome(line.trim()) {
                // Fail closed if the stream ever emits an error or malformed
                // done frame, even if an unexpected later frame follows it.
                if terminal_outcome != Some(DreamOutcome::Failed) {
                    terminal_outcome = Some(outcome);
                }
            }
        }
    }
    if !stream_failed && !buf.trim().is_empty() {
        if let Some(outcome) = dream_frame_outcome(buf.trim()) {
            if terminal_outcome != Some(DreamOutcome::Failed) {
                terminal_outcome = Some(outcome);
            }
        }
    }
    let outcome = if stream_failed {
        DreamOutcome::Failed
    } else {
        terminal_outcome.unwrap_or(DreamOutcome::Failed)
    };
    (outcome, listed_sessions)
}

/// AutoGenesis SEPL commit gate: find shadow files staged by the dream under
/// the project `.nonoclaw/` tree (skills + APPEND_SYSTEM.md), and evaluate-
/// gate-commit each. The gate uses the most recent `run_outcome` since the
/// dream started — via `default_gate` (status `done` && reward ≥ 0.5).
/// When no outcome exists yet (first cycle), a bench pass substitutes; if
/// neither is available the shadows are left in place for the next cycle
/// (no data → no commit, no discard). All failures are soft.
fn evolution_commit_gate(cwd: &Path, sessions_dir: &Path) {
    let nonoclaw = cwd.join(".nonoclaw");
    let mut shadows = Vec::new();
    for root in [nonoclaw.join("skills"), nonoclaw.clone()] {
        collect_shadows(&root, &mut shadows);
    }
    if shadows.is_empty() {
        return;
    }
    // Freshest outcome since the dream began staging.
    let now = SystemTime::now();
    let window_start = now
        .checked_sub(Duration::from_secs(3600 * 2))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let recent = scan_run_outcomes(sessions_dir, window_start);
    let latest = recent
        .iter()
        .max_by(|a, b| a.reward.partial_cmp(&b.reward).unwrap());
    for shadow in shadows {
        // Strip the `.shadow` suffix before deriving the canonical resource
        // identity; history, logs, commit, and restore must name the live file.
        let live_file = shadow.with_extension("");
        let resource = match super::evolution::resource_identity(&nonoclaw, &live_file) {
            Ok(resource) => resource,
            Err(error) => {
                tracing::warn!(kind = ?error.kind(), "evolution: rejected unsafe shadow path");
                continue;
            }
        };
        let outcome = super::evolution::commit_gated(&live_file, &nonoclaw, || match latest {
            Some(outcome) => super::evolution::default_gate(&outcome.status, outcome.reward),
            None => Err("no outcome since staging; deferring".into()),
        });
        match outcome {
            Ok(super::evolution::CommitOutcome::Committed) => {
                tracing::info!(resource = %resource, "evolution: skill/system shadow committed")
            }
            Ok(super::evolution::CommitOutcome::Rejected(reason)) => {
                tracing::info!(resource = %resource, %reason, "evolution: shadow rejected")
            }
            Ok(super::evolution::CommitOutcome::RecoveryRequired {
                transaction,
                live_state,
            }) => tracing::error!(
                resource = %resource,
                %transaction,
                ?live_state,
                "evolution: atomic cutover needs explicit restore or manual recovery"
            ),
            Ok(super::evolution::CommitOutcome::NoShadow) => {}
            Err(error) => {
                tracing::warn!(resource = %resource, kind = ?error.kind(), "evolution: commit failed closed")
            }
        }
    }
}

fn collect_shadows(root: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(root).ok().into_iter().flatten().flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            collect_shadows(&path, out);
        } else if file_type.is_file()
            && path.extension().and_then(|extension| extension.to_str()) == Some("shadow")
        {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pass_rate_reads_summary_line() {
        let out = "✅ PASS hello_world\n\n=== 2/3 tasks passed ===\n";
        assert!((parse_pass_rate(out).unwrap() - 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(parse_pass_rate("no summary here"), None);
        assert_eq!(parse_pass_rate("=== 0/0 tasks passed ==="), None);
    }

    #[test]
    fn bench_regression_supersedes_newest_fact() {
        let base = std::env::temp_dir().join("dream_bench_loop_test");
        let _ = std::fs::remove_dir_all(&base);
        let project = base.join("project");
        let facts = project.join(".nonoclaw/memory/facts");
        std::fs::create_dir_all(&facts).unwrap();
        let old_fact = facts.join("aaa-old.md");
        let new_fact = facts.join("zzz-new.md");
        let fm = |name: &str| {
            format!("---\nname: {name}\ntitle: t\ntype: convention\nimportance: 0.5\nconfidence: 0.5\ntags: []\nsources: []\n---\nbody\n")
        };
        std::fs::write(&old_fact, fm("aaa-old")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&new_fact, fm("zzz-new")).unwrap();

        // Newest fact is zzz-new (mtime ordering).
        assert_eq!(newest_fact(&facts).unwrap(), new_fact);

        // Baseline record.
        let history = project.join("bench_history.json");
        assert_eq!(read_pass_rate(&history), None);
        write_pass_rate(&history, 1.0, false);
        assert_eq!(read_pass_rate(&history), Some(1.0));

        // Regression → newest fact superseded, old untouched.
        let rollback = "zzz-new.rollback";
        nonoclaw_tools::memory::supersede_fact_by_path(
            &new_fact,
            rollback,
            "bench regression: smoke pass rate dropped",
        )
        .unwrap();
        let raw = std::fs::read_to_string(&new_fact).unwrap();
        assert!(raw.contains("superseded_by: zzz-new.rollback"), "{raw}");
        assert!(raw.contains("superseded_reason: bench regression"), "{raw}");
        let old_raw = std::fs::read_to_string(&old_fact).unwrap();
        assert!(!old_raw.contains("superseded_by"));
    }

    #[test]
    fn dream_lock_excludes_second_process() {
        let base = std::env::temp_dir().join("dream_lock_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        // First acquisition succeeds (holds the lock).
        let lock = DreamLock::try_acquire(&base);
        assert!(lock.is_some(), "first process should acquire the lock");

        // Second acquisition on the same project dir must be refused — this
        // is the CLI-serve vs desktop-serve double-trigger we are guarding.
        assert!(
            DreamLock::try_acquire(&base).is_none(),
            "second process must be excluded while the first holds the lock"
        );

        // Releasing (drop) frees it for the next process.
        drop(lock);
        assert!(
            DreamLock::try_acquire(&base).is_some(),
            "lock must be re-acquirable after release"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reward_brief_failure_distribution_buckets_and_skips_zero_turn_noise() {
        let dir = std::env::temp_dir().join("dream_failure_dist_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(
            dir.join("dist111111111-aaaa.jsonl"),
            concat!(
                "{\"kind\":\"session\",\"id\":\"d1\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r1\",\"status\":\"done\",\"reward\":0.6,\"turns\":8,\"detail\":\"max turns reached\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r2\",\"status\":\"done\",\"reward\":0.6,\"turns\":9,\"detail\":\"stream interrupted mid tool-call; recovery budget exhausted\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r3\",\"status\":\"cancelled\",\"reward\":-0.3,\"turns\":0,\"detail\":\"user requested cancellation\"}\n",
            ),
        )
        .unwrap();

        let brief = reward_brief(&dir, SystemTime::now() - DREAM_BRIEF_WINDOW);
        assert!(
            brief.contains("失败类别分布"),
            "distribution section present: {brief}"
        );
        assert!(
            brief.contains("max_turns × 1"),
            "max_turns bucketed: {brief}"
        );
        assert!(
            brief.contains("truncation_mid_toolcall × 1"),
            "mid tool-call bucketed: {brief}"
        );
        let dist_line = brief
            .lines()
            .find(|l| l.starts_with("失败类别分布"))
            .expect("distribution line exists");
        assert!(
            !dist_line.contains("cancelled"),
            "zero-turn cancel noise excluded from distribution: {brief}"
        );
    }

    #[test]
    fn reward_brief_cache_triage_lists_low_hit_runs_and_skips_legacy() {
        let dir = std::env::temp_dir().join("dream_cache_brief_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // One low-hit run (30%), one healthy run (90%), one legacy run
        // (no cache fields — must not be counted in either direction).
        std::fs::write(
            dir.join("lowhit00000000-aaaa.jsonl"),
            concat!(
                "{\"kind\":\"session\",\"id\":\"l\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r1\",\"status\":\"done\",\"reward\":1.0,\"turns\":2,\"detail\":\"ok\",\"input_tokens\":10000,\"cache_read_tokens\":3000}\n",
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("healthy0000000-bbbb.jsonl"),
            concat!(
                "{\"kind\":\"session\",\"id\":\"h\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r2\",\"status\":\"done\",\"reward\":1.0,\"turns\":2,\"detail\":\"ok\",\"input_tokens\":10000,\"cache_read_tokens\":9000}\n",
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("legacy00000000-cccc.jsonl"),
            concat!(
                "{\"kind\":\"session\",\"id\":\"g\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r3\",\"status\":\"done\",\"reward\":1.0,\"turns\":2,\"detail\":\"ok\"}\n",
            ),
        )
        .unwrap();

        let brief = reward_brief(&dir, SystemTime::now() - DREAM_BRIEF_WINDOW);
        // Overall = (3000+9000)/(10000+10000) = 60%.
        assert!(
            brief.contains("Cache 简报"),
            "cache section present: {brief}"
        );
        assert!(
            brief.contains("60%"),
            "overall hit rate aggregated: {brief}"
        );
        assert!(brief.contains("lowhit00"), "low-hit run listed: {brief}");
        assert!(
            !brief.contains("healthy000"),
            "healthy run not flagged: {brief}"
        );
        assert!(
            !brief.contains("legacy0000"),
            "legacy run without cache fields skipped: {brief}"
        );
    }

    #[test]
    fn dream_session_filter_uses_structured_tag_entry() {
        let dir = std::env::temp_dir().join(format!(
            "dream-scan-structured-tag-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("dream.jsonl"),
            r#"{"kind":"session","id":"dream-session-id","cwd":"/tmp","model":"test","started":"now"}
{"kind":"tag", "tag": "dream"}
{"kind":"run_outcome","session_id":"dream-session-id","status":"error","reward":-1.0,"turns":1,"detail":"truncated","ts":9999999999}"#,
        )
        .unwrap();
        let (brief, listed) =
            reward_brief_with_ledger(&dir, SystemTime::UNIX_EPOCH, &Default::default(), 0);
        assert!(brief.contains("没有带 reward 标签的新轨迹"));
        assert!(listed.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reward_brief_cache_triage_detects_anthropic_dialect_denominator() {
        let dir = std::env::temp_dir().join("dream_cache_dialect_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Anthropic semantics: `input_tokens` EXCLUDES its cache siblings, so
        // the naive read/input ratio is inflated (977%-style absurdities) and
        // the denominator must include the siblings.
        std::fs::write(
            dir.join("anthhigh0-aaaa.jsonl"),
            concat!(
                "{\"kind\":\"session\",\"id\":\"a\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r1\",\"status\":\"done\",\"reward\":1.0,\"turns\":2,\"detail\":\"ok\",\"input_tokens\":10000,\"cache_read_tokens\":97700,\"cache_creation_tokens\":0}\n",
            ),
        )
        .unwrap();
        // Same shape, genuinely low hit even on the corrected denominator.
        std::fs::write(
            dir.join("anthlow00-bbbb.jsonl"),
            concat!(
                "{\"kind\":\"session\",\"id\":\"b\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r2\",\"status\":\"done\",\"reward\":1.0,\"turns\":2,\"detail\":\"ok\",\"input_tokens\":10000,\"cache_read_tokens\":3000,\"cache_creation_tokens\":0}\n",
            ),
        )
        .unwrap();

        let brief = reward_brief(&dir, SystemTime::now() - DREAM_BRIEF_WINDOW);
        // Corrected overall = (97700+3000)/((10000+97700)+10000) = 86%. The
        // unfixed code prints 504% here.
        assert!(
            brief.contains("86%"),
            "anthropic-denominator overall hit rate: {brief}"
        );
        assert!(!brief.contains("504%"), "no inflated ratio: {brief}");
        assert!(brief.contains("anthlow0"), "low-hit run listed: {brief}");
        assert!(
            !brief.contains("anthhigh"),
            "high-hit anthropic run not flagged: {brief}"
        );
    }

    #[test]
    fn reward_brief_aggregates_and_targets_worst() {
        let dir = std::env::temp_dir().join("dream_reward_brief_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();

        let work = dir.join("work11111111-aaaa.jsonl");
        std::fs::write(
            &work,
            concat!(
                "{\"kind\":\"session\",\"id\":\"w\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r1\",\"status\":\"done\",\"reward\":1.0,\"turns\":2,\"detail\":\"ok\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r2\",\"status\":\"error\",\"reward\":-1.0,\"turns\":0,\"detail\":\"provider 500\"}\n",
            ),
        )
        .unwrap();
        let other = dir.join("other22222222-bbbb.jsonl");
        std::fs::write(
            &other,
            concat!(
                "{\"kind\":\"session\",\"id\":\"o\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r3\",\"status\":\"cancelled\",\"reward\":-0.3,\"turns\":1,\"detail\":\"user requested cancellation\"}\n",
            ),
        )
        .unwrap();
        // A dream session whose own outcome must NOT be counted.
        let dream = dir.join("dream33333333-cccc.jsonl");
        std::fs::write(
            &dream,
            concat!(
                "{\"kind\":\"tag\",\"tag\":\"dream\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r4\",\"status\":\"done\",\"reward\":1.0,\"turns\":9,\"detail\":\"dream done\"}\n",
            ),
        )
        .unwrap();
        // A bench-smoke harness session (marker tasks run after every dream)
        // is machine-generated the same way — excluded from the brief.
        let smoke = dir.join("smoke55555555-eeee.jsonl");
        std::fs::write(
            &smoke,
            concat!(
                "{\"kind\":\"tag\",\"tag\":\"bench-smoke\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r6\",\"status\":\"done\",\"reward\":1.0,\"turns\":4,\"detail\":\"smoke ok\"}\n",
            ),
        )
        .unwrap();
        // A session with a pre-label (old) mtime: excluded by `since`.
        let stale = dir.join("stale44444444-dddd.jsonl");
        std::fs::write(
            &stale,
            "{\"kind\":\"run_outcome\",\"run_id\":\"r5\",\"status\":\"done\",\"reward\":1.0,\"turns\":1,\"detail\":\"old\"}\n",
        )
        .unwrap();
        let old = std::fs::File::options().write(true).open(&stale).unwrap();
        old.set_modified(now - DREAM_BRIEF_WINDOW - Duration::from_secs(600))
            .unwrap();
        drop(old);

        let brief = reward_brief(&dir, now - DREAM_BRIEF_WINDOW);
        assert!(
            brief.contains("done × 1"),
            "done count excludes dream+stale+smoke: {brief}"
        );
        assert!(brief.contains("cancelled × 1"), "cancelled count: {brief}");
        assert!(
            brief.contains("error × 0"),
            "0-turn error filtered as noise: {brief}"
        );
        assert!(
            brief.contains("work1111"),
            "worst-first pointer to work session: {brief}"
        );
        assert!(
            brief.contains("other222"),
            "pointer to cancelled session: {brief}"
        );
        assert!(
            !brief.contains("provider 500"),
            "0-turn error detail not surfaced: {brief}"
        );
        assert!(!brief.contains("dream3333"), "dream session excluded");
        assert!(!brief.contains("smoke5555"), "bench-smoke session excluded");
        assert!(!brief.contains("r5"), "stale outcome excluded");
        assert!(
            brief.chars().count() <= 620,
            "brief capped: {}",
            brief.chars().count()
        );
    }

    #[test]
    fn scan_filters_zero_turn_non_done_noise() {
        let dir = std::env::temp_dir().join("dream_scan_zero_turn");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        let f = dir.join("noise11111111-aaaa.jsonl");
        std::fs::write(
            &f,
            concat!(
                "{\"kind\":\"run_outcome\",\"run_id\":\"r1\",\"status\":\"error\",\"reward\":-1.0,\"turns\":0,\"detail\":\"upstream service is temporarily unavailable\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r2\",\"status\":\"cancelled\",\"reward\":-1.0,\"turns\":0,\"detail\":\"user requested cancellation\"}\n",
                "{\"kind\":\"run_outcome\",\"run_id\":\"r3\",\"status\":\"cancelled\",\"reward\":-0.3,\"turns\":4,\"detail\":\"real aborted trajectory\"}\n",
            ),
        )
        .unwrap();
        let out = scan_run_outcomes(&dir, now - DREAM_BRIEF_WINDOW);
        assert_eq!(
            out.len(),
            1,
            "only the 4-turn cancelled run survives: {out:?}"
        );
        assert_eq!(out[0].turns, 4);
        assert_eq!(out[0].detail, "real aborted trajectory");
    }

    #[test]
    fn scan_window_uses_entry_ts_not_file_mtime() {
        // Fact: reward brief windows were sliced by file mtime, so an entry
        // whose run_outcome.ts is newer than `since` was permanently invisible
        // when the file's mtime was older (compaction rewrite, cross-dream
        // ledger write touching another file first, restored backup).
        let dir = std::env::temp_dir().join("dream_scan_entry_ts");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        let now_secs = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let stale_secs = now_secs - 10 * 24 * 3600;
        // File mtime is set 10 days in the past; the entry inside carries a
        // fresh ts (now). Under mtime-only filtering this entry is invisible.
        let f = dir.join("oldfile111111-aaaa.jsonl");
        std::fs::write(
            &f,
            format!(
                "{{\"kind\":\"run_outcome\",\"run_id\":\"fresh1\",\"status\":\"error\",\"reward\":-1.0,\"turns\":5,\"detail\":\"fresh failure in old file\",\"ts\":{now_secs}}}\n"
            ),
        )
        .unwrap();
        filetime::set_file_mtime(&f, filetime::FileTime::from_unix_time(stale_secs as i64, 0))
            .unwrap();
        let out = scan_run_outcomes(&dir, now - DREAM_BRIEF_WINDOW);
        assert_eq!(
            out.len(),
            1,
            "entry with fresh ts in an old-mtime file must be visible: {out:?}"
        );
        assert_eq!(out[0].run_id, "fresh1");

        // Legacy rows without a ts field still fall back to file mtime.
        let f2 = dir.join("legacy1111111-aaaa.jsonl");
        std::fs::write(
            &f2,
            "{\"kind\":\"run_outcome\",\"run_id\":\"legacy1\",\"status\":\"done\",\"reward\":0.0,\"turns\":1,\"detail\":\"no ts field\"}\n",
        )
        .unwrap();
        filetime::set_file_mtime(
            &f2,
            filetime::FileTime::from_unix_time(stale_secs as i64, 0),
        )
        .unwrap();
        let out2 = scan_run_outcomes(&dir, now - DREAM_BRIEF_WINDOW);
        assert!(
            out2.iter().all(|o| o.run_id != "legacy1"),
            "legacy ts-less row in a stale-mtime file stays excluded: {out2:?}"
        );
    }

    #[test]
    fn ledger_skips_analyzed_sessions_in_brief() {
        let dir = std::env::temp_dir().join("dream_ledger_skip");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        let f = dir.join("sess11111111-aaaa.jsonl");
        std::fs::write(
            &f,
            "{\"kind\":\"run_outcome\",\"run_id\":\"r1\",\"status\":\"error\",\"reward\":-1.0,\"turns\":7,\"detail\":\"boom\"}\n",
        )
        .unwrap();
        let mut analyzed = std::collections::HashSet::new();
        analyzed.insert("sess11111111-aaaa".to_string());
        let (brief, listed) =
            reward_brief_with_ledger(&dir, now - DREAM_BRIEF_WINDOW, &analyzed, 0);
        assert!(
            brief.contains("均已被此前 dream 完整分析"),
            "no-increment brief: {brief}"
        );
        assert!(listed.is_empty(), "nothing listed for re-review");

        // Without the ledger entry the session is listed with its full id.
        let (brief2, listed2) =
            reward_brief_with_ledger(&dir, now - DREAM_BRIEF_WINDOW, &Default::default(), 0);
        assert!(
            brief2.contains("boom"),
            "unanalyzed session surfaces: {brief2}"
        );
        assert_eq!(listed2, vec!["sess11111111-aaaa".to_string()]);
    }

    #[test]
    fn ledger_resurfaces_runs_appended_after_last_dream() {
        // Regression for the per-session ledger blind spot: a session
        // already in the ledger receives a NEW run (user hits "continue").
        // The new run's outcome is stamped after the last dream finished, so
        // it must be surfaced despite the session-level exclusion.
        let dir = std::env::temp_dir().join("dream_ledger_new_runs");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("sess22222222-aaaa.jsonl");
        let old_ts = 1000u64;
        let new_ts = 2000u64;
        std::fs::write(
            &f,
            format!(
                concat!(
                    "{{\"kind\":\"run_outcome\",\"run_id\":\"r1\",\"status\":\"done\",\"reward\":1.0,\"turns\":4,\"detail\":\"ok\",\"ts\":{old}}}\n",
                    "{{\"kind\":\"run_outcome\",\"run_id\":\"r2\",\"status\":\"error\",\"reward\":-1.0,\"turns\":6,\"detail\":\"max_tokens\",\"ts\":{new}}}\n"
                ),
                old = old_ts,
                new = new_ts,
            ),
        )
        .unwrap();
        let mut analyzed = std::collections::HashSet::new();
        analyzed.insert("sess22222222-aaaa".to_string());
        // The fixture uses small synthetic ts values (1000/2000). Open the
        // window to the epoch so the per-entry ts filter admits both runs;
        // the assertion under test is ledger resurfacing, not window bounds.
        let (brief, listed) =
            reward_brief_with_ledger(&dir, SystemTime::UNIX_EPOCH, &analyzed, 1500);
        assert!(
            brief.contains("max_tokens"),
            "post-dream run on analyzed session must surface: {brief}"
        );
        assert_eq!(listed, vec!["sess22222222-aaaa".to_string()]);
    }

    #[test]
    fn marker_roundtrip_preserves_ledger_and_legacy_shape() {
        let dir = std::env::temp_dir().join("dream_marker_roundtrip");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("last_dream.json");

        // Legacy shape: timestamp only, no ledger.
        std::fs::write(&marker, "{\"finished_at\":1787804456}").unwrap();
        assert!(read_analyzed_sessions(&marker).is_empty());

        // Roundtrip: write then read back.
        write_dream_marker(&marker, &["aaaa1111-aaaa".into(), "bbbb2222-bbbb".into()]);
        let back = read_analyzed_sessions(&marker);
        assert_eq!(back.len(), 2);
        assert!(back.contains("aaaa1111-aaaa") && back.contains("bbbb2222-bbbb"));

        // Garbage marker degrades to empty ledger.
        std::fs::write(&marker, "not json").unwrap();
        assert!(read_analyzed_sessions(&marker).is_empty());
    }

    #[test]
    fn reward_brief_empty_when_no_outcomes() {
        let dir = std::env::temp_dir().join("dream_reward_brief_empty");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let brief = reward_brief(&dir, SystemTime::now() - DREAM_BRIEF_WINDOW);
        assert!(
            brief.contains("没有"),
            "degraded brief explains absence: {brief}"
        );
    }

    fn outcome(session: &str, status: &str, reward: f64) -> OutcomeSummary {
        OutcomeSummary {
            session_id: session.into(),
            run_id: format!("{session}-r"),
            status: status.into(),
            reward,
            turns: 5,
            detail: "d".into(),
            ts: 0,
            input_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            api_format: String::new(),
        }
    }

    #[test]
    fn aggregate_sessions_ranks_volatile_and_difficult_first() {
        // s-volatile: mixed outcomes (high std, mid mean) → should outrank
        // s-steady-good (low std, high mean) even though its mean is worse.
        let out = vec![
            outcome("s-steady-good", "done", 1.0),
            outcome("s-volatile", "done", 1.0),
            outcome("s-volatile", "error", -1.0),
            outcome("s-flat-bad", "error", -1.0),
        ];
        let sessions = aggregate_sessions(&out);
        let names: Vec<&str> = sessions.iter().map(|s| s.session_id.as_str()).collect();
        // s-flat-bad: max difficulty, zero uncertainty; s-volatile: mid both.
        // Both must outrank the clean session; the clean one sorts last.
        assert_eq!(names.last(), Some(&"s-steady-good"));
        assert!(names.contains(&"s-flat-bad") && names.contains(&"s-volatile"));
        let vol = sessions
            .iter()
            .find(|s| s.session_id == "s-volatile")
            .unwrap();
        assert!((vol.std - 1.0).abs() < 1e-9, "std was {}", vol.std);
    }

    #[test]
    fn elbow_select_cuts_at_sharpest_curvature() {
        // Sharp drop after the 2nd element → elbow at index 2.
        let pri = [1.0, 0.9, 0.2, 0.15, 0.1];
        assert_eq!(elbow_select(&pri), 2);
        // Flat curve → keeps all (capped).
        assert_eq!(elbow_select(&[0.5, 0.5, 0.5, 0.5]), 4);
        // Fewer than 3 → take all.
        assert_eq!(elbow_select(&[0.9, 0.1]), 2);
    }

    #[test]
    fn reward_brief_lists_priority_sessions_and_contrast_instruction() {
        let dir = std::env::temp_dir().join("dream_reward_brief_priority");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lines = [
            r#"{"type":"user","text":"t"}"#.to_string(),
            r#"{"kind":"run_outcome","run_id":"r1","status":"error","reward":-1.0,"turns":6,"detail":"boom"}"#.to_string(),
        ];
        std::fs::write(dir.join("abc.jsonl"), lines.join("\n") + "\n").unwrap();
        let brief = reward_brief(&dir, SystemTime::now() - DREAM_BRIEF_WINDOW);
        assert!(brief.contains("重点复盘"), "has review section: {brief}");
        assert!(
            brief.contains("对比反思"),
            "has contrastive instruction: {brief}"
        );
        assert!(brief.contains("boom"), "cites worst detail: {brief}");
    }

    #[test]
    fn dream_prompt_embeds_reward_brief_and_keeps_phases() {
        let plain = dream_prompt();
        for phase in ["碎片收集", "关联分析", "知识萃取·即写", "改进建议落盘"]
        {
            assert!(plain.contains(phase), "missing phase {phase}");
        }
        // Inline-write discipline: no separate deferred-persistence phase.
        assert!(plain.contains("立即用 Write 落盘"));
        // The brief (with its 【Reward 简报】 header) only appears when provided;
        // the plain prompt mentions "Reward 简报" only in phase-1 guidance,
        // never as an actual injected section.
        assert!(
            !plain.contains("【Reward 简报】"),
            "plain prompt has no brief section"
        );
        let guided = dream_prompt_with_brief(
            Some(
                "【Reward 简报】done × 3，cancelled × 1，error × 0。\n重点复盘：\n- session abcdef12 · run 12345678（cancelled，reward -0.3）：user stop\n".into(),
            ),
            None,
        );
        assert!(guided.contains("abcdef12"), "brief pointer embedded");
        assert!(guided.contains("碎片收集"));
        // Brief must come before the phases so it frames them.
        assert!(guided.find("Reward 简报").unwrap() < guided.find("碎片收集").unwrap());
    }

    #[test]
    fn dream_prompt_includes_absolute_sessions_dir() {
        let prompt = dream_prompt_with_brief(None, Some(Path::new("/tmp/project/sessions")));
        assert!(prompt.contains("会话目录：/tmp/project/sessions"));
        assert!(prompt.contains("ls -t"));
        assert!(prompt.contains("dream tag"));
        assert!(!prompt.contains("会话目录：/tmp/projectsessions"));
    }

    #[test]
    fn dream_prompt_marks_and_skips_own_live_transcript() {
        let prompt = dream_prompt_with_brief(None, None);
        // The own-session placeholder sits in phase 1 (the `ls -t` instruction),
        // before phase 2, so the dream skips its own live transcript.
        let phase_two = prompt.find("2. 【关联分析】").unwrap();
        let placeholder = prompt.find(DREAM_OWN_SESSION_PLACEHOLDER).unwrap();
        assert!(
            placeholder < phase_two,
            "own-session placeholder must be in phase 1"
        );

        // Injection names the live transcript in phase 1 and leaves no
        // placeholder behind.
        let injected = inject_own_session_id(&prompt, "abc123");
        assert!(
            !injected.contains(DREAM_OWN_SESSION_PLACEHOLDER),
            "injection must replace the placeholder"
        );
        let id = injected.find("abc123.jsonl").unwrap();
        assert!(id < phase_two, "injected transcript must be in phase 1");
    }

    #[test]
    fn truncation_marker_dedup_hint() {
        assert!(
            truncation_marker(0).is_empty(),
            "first attempt has no marker"
        );
        let m = truncation_marker(2);
        assert!(m.contains("已被截断的 dream 分析过 2 次"), "marker: {m}");
        assert!(
            m.contains("增量"),
            "marker should point at delta collection"
        );
    }

    #[test]
    fn normalize_dream_beads_clamps_and_fixes_status() {
        let dir = std::env::temp_dir().join("dream_bead_norm_test");
        let beads = dir.join(".nonoclaw/memory/beads");
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&beads).unwrap();
        // Priority out of range (dream hallucinated 9) + bogus status.
        std::fs::write(
            beads.join("aaa.md"),
            "---\nid: aaa\ntitle: t\nstatus: weird\npriority: 9\n---\nbody\n",
        )
        .unwrap();
        // Well-formed bead must be left alone.
        std::fs::write(
            beads.join("bbb.md"),
            "---\nid: bbb\ntitle: t2\nstatus: todo\npriority: 5\n---\nbody2\n",
        )
        .unwrap();
        let fixed = normalize_dream_beads(&dir);
        assert_eq!(fixed, 1, "only the malformed bead is rewritten");
        let reloaded = nonoclaw_tools::memory::load_beads(&dir);
        let a = reloaded.iter().find(|b| b.id == "aaa").unwrap();
        assert_eq!(a.priority, 7, "priority clamped to 7");
        assert_eq!(a.status, nonoclaw_tools::memory::BeadStatus::Todo);
        let b = reloaded.iter().find(|b| b.id == "bbb").unwrap();
        assert_eq!(b.priority, 5, "good bead untouched");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn fingerprint_ignores_dream_sessions() {
        let dir = std::env::temp_dir()
            .join(format!("dream-fingerprint-{}", uuid::Uuid::new_v4()))
            .join("sessions");
        std::fs::create_dir_all(&dir).unwrap();
        let user = dir.join("user.jsonl");
        std::fs::write(&user, r#"{"kind":"session","id":"user"}"#).unwrap();
        let initial = session_fingerprint(&dir).unwrap();
        std::fs::write(
            dir.join("dream.jsonl"),
            r#"{"kind":"session","id":"dream"}
{"kind":"tag","tag":"dream"}
{"kind":"run_outcome","session_id":"dream","status":"done"}"#,
        )
        .unwrap();
        assert_eq!(session_fingerprint(&dir), Some(initial));
        std::fs::remove_dir_all(dir.parent().unwrap()).ok();
    }

    #[test]
    fn fingerprint_changes_when_sessions_change() {
        let dir = std::env::temp_dir().join("dream_fp_test");
        std::fs::create_dir_all(&dir).unwrap();
        for f in dir.read_dir().unwrap().flatten() {
            let _ = std::fs::remove_file(f.path());
        }
        let a = dir.join("a.jsonl");
        std::fs::write(&a, "x").unwrap();
        let fp1 = session_fingerprint(&dir).unwrap();
        assert_eq!(fp1.0, 1);
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("b.jsonl"), "y").unwrap();
        let fp2 = session_fingerprint(&dir).unwrap();
        assert_eq!(fp2.0, 2);
        assert_ne!(fp1, fp2);
        // No change → same fingerprint (idempotent, no re-dream).
        assert_eq!(session_fingerprint(&dir).unwrap(), fp2);
    }

    #[test]
    fn non_jsonl_files_ignored() {
        let dir = std::env::temp_dir().join("dream_fp_test2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        assert!(session_fingerprint(&dir).is_none()); // no jsonl → None
    }

    #[test]
    fn dream_prompt_has_four_phases() {
        let p = dream_prompt();
        for phase in ["碎片收集", "关联分析", "知识萃取·即写", "改进建议落盘"]
        {
            assert!(p.contains(phase), "missing phase {phase}");
        }
        // Inline-write discipline (bead dream-waterfall): extraction and
        // persistence are ONE phase — no "analyze everything, then write"
        // batching that a mid-run truncation wipes to zero.
        assert!(
            p.contains("立即用 Write 落盘"),
            "extraction must write inline, not batch"
        );
        assert!(
            p.contains("绝不推迟或留委托"),
            "in-scope memory writes must happen in the same dream"
        );
        assert!(p.contains("memory/beads/"), "phase 4 must target beads dir");
        // Facts/beads paths must carry the `.nonoclaw/` prefix — bare
        // `memory/facts/` wording caused agents to write to the repo top level,
        // where the engine never loads them (silent strays).
        for bare in ["写入 memory/", "写入 memory/facts"] {
            assert!(
                !p.contains(bare),
                "prompt must not use bare relative path: {bare}"
            );
        }
        assert!(
            p.contains(".nonoclaw/memory/facts/"),
            "facts path needs .nonoclaw prefix"
        );
    }

    #[test]
    fn headroom_gate_skips_all_clean_windows() {
        let clean = vec![
            OutcomeSummary {
                session_id: "a".into(),
                run_id: "r".into(),
                status: "done".into(),
                reward: 1.0,
                turns: 2,
                detail: String::new(),
                ts: 0,
                input_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                api_format: String::new(),
            },
            OutcomeSummary {
                session_id: "b".into(),
                run_id: "r".into(),
                status: "done".into(),
                reward: 1.0,
                turns: 2,
                detail: String::new(),
                ts: 0,
                input_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                api_format: String::new(),
            },
        ];
        assert!(!has_headroom(&clean), "saturated window skips dreaming");
        let dirty = vec![
            OutcomeSummary {
                session_id: "a".into(),
                run_id: "r".into(),
                status: "done".into(),
                reward: 1.0,
                turns: 2,
                detail: String::new(),
                ts: 0,
                input_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                api_format: String::new(),
            },
            OutcomeSummary {
                session_id: "c".into(),
                run_id: "r".into(),
                status: "error".into(),
                reward: -1.0,
                turns: 3,
                detail: String::new(),
                ts: 0,
                input_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                api_format: String::new(),
            },
        ];
        assert!(has_headroom(&dirty), "one non-done outcome is headroom");
        // Empty windows are handled by the scheduler guard (`!fresh.is_empty()`),
        // so `has_headroom` itself may return false here without effect.
        assert!(!has_headroom(&[]));
    }

    #[test]
    fn dream_prompt_mentions_shadow_proposal_path() {
        let p = dream_prompt_with_brief(None, None);
        assert!(p.contains("shadow"), "prompt must instruct shadow staging");
    }

    #[test]
    fn cache_denominator_uses_the_persisted_dialect_label() {
        // Anthropic dialect: input EXCLUDES cache siblings, so the full
        // prompt (denominator) must add them back — even when the hit rate
        // is middling (siblings < input), which is exactly the case the old
        // counter-shape heuristic misclassified as OpenAI-style.
        let denom = cache_denominator(50_000, 40_000, 8_000, "anthropic");
        assert_eq!(denom, 98_000, "anthropic label must include siblings");

        // OpenAI dialect: prompt_tokens already embeds cached tokens; adding
        // siblings would double-count.
        let denom = cache_denominator(50_000, 40_000, 0, "openai");
        assert_eq!(denom, 50_000, "openai label must not add siblings");

        // Legacy row (no label): fall back to the counter-shape heuristic.
        // Siblings exceed input => Anthropic shape.
        assert_eq!(cache_denominator(10_000, 40_000, 8_000, ""), 58_000);
        // Siblings below input => cannot tell; keep input alone (old behavior).
        assert_eq!(cache_denominator(50_000, 40_000, 8_000, ""), 50_000);
    }
}
