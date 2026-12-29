//! Canonical session registration and revisioned peer synchronization.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use nonoclaw_api::normalize_usage_to_anthropic_shape;
use nonoclaw_engine::session::CumulativeUsageWire;
use nonoclaw_engine::{ResolvedConfig, RunController, Session, SessionService};
use tokio::sync::{watch, Mutex, Notify};

use super::protocol::{messages_loaded, send_msg_ok, Tx};

#[derive(Clone)]
pub(super) struct SessionHandle {
    pub session: Session,
}

pub(super) type SharedHandle = Arc<Mutex<Option<SessionHandle>>>;

struct SharedEntry {
    feed: super::live::RunFeed,
    handle: SharedHandle,
    peers: Vec<Tx>,
}

struct ActiveRun {
    lease_id: u64,
    /// Human-readable work label shown when an exclusive operation is blocked.
    description: String,
    controller: Option<RunController>,
    /// A stop can arrive during run startup, before the controller has been
    /// attached. Keep it until `set_controller` makes cancellation visible to
    /// the engine instead of returning a false no-op.
    pending_cancel: Option<String>,
    done: watch::Receiver<bool>,
}

const RUN_CANCEL_WAIT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CancelRunResult {
    NotFound,
    Cancelling,
    NotCancellable,
    TimedOut,
}

/// Ownership token for one session's active run/work slot. Normal completion
/// calls `finish`. If an agent task is aborted or panics, Drop cancels its
/// controller and keeps the slot reserved until the detached supervisor has
/// committed a terminal, preventing a second writer from entering early.
pub(super) struct RunLease {
    active_runs: Arc<Mutex<HashMap<String, ActiveRun>>>,
    session_id: String,
    lease_id: u64,
    controller: Option<RunController>,
    done_tx: Option<watch::Sender<bool>>,
    /// Woken whenever this session's run lease finishes, so the server can
    /// drain queued runs. Per session: a global notify would let a waiter for
    /// session B consume the wakeup meant for session A's queue.
    drain_notify: Option<Arc<Notify>>,
    released: bool,
}

impl RunLease {
    pub(super) fn terminal_status(&self) -> Option<nonoclaw_engine::RunTerminalStatus> {
        self.controller
            .as_ref()
            .and_then(|controller| controller.terminal().map(|terminal| terminal.status))
    }

    /// Attach the controller after reserving the session but before starting
    /// the engine. This lets callers take a consistent session snapshot while
    /// already owning the one-writer slot.
    pub(super) async fn set_controller(&mut self, controller: RunController) -> Result<(), ()> {
        let mut active = self.active_runs.lock().await;
        let Some(run) = active.get_mut(&self.session_id) else {
            return Err(());
        };
        if run.lease_id != self.lease_id || run.controller.is_some() {
            return Err(());
        }
        run.controller = Some(controller.clone());
        let pending_cancel = run.pending_cancel.take();
        self.controller = Some(controller);
        drop(active);
        if let Some(reason) = pending_cancel {
            self.controller
                .as_ref()
                .expect("controller was just attached")
                .cancel(reason);
        }
        Ok(())
    }

    /// Set the user-facing label once the run request is known. The generic
    /// session label remains in place for short internal work such as compact.
    pub(super) async fn set_description(&self, description: impl Into<String>) {
        let description = description.into();
        let mut active = self.active_runs.lock().await;
        if let Some(run) = active.get_mut(&self.session_id) {
            if run.lease_id == self.lease_id && !description.trim().is_empty() {
                run.description = description;
            }
        }
    }

    pub(super) async fn finish(mut self) {
        {
            let mut active = self.active_runs.lock().await;
            if active
                .get(&self.session_id)
                .is_some_and(|run| run.lease_id == self.lease_id)
            {
                active.remove(&self.session_id);
            }
        }
        if let Some(done_tx) = self.done_tx.take() {
            let _ = done_tx.send(true);
        }
        if let Some(notify) = self.drain_notify.take() {
            notify.notify_waiters();
        }
        self.released = true;
    }
}

impl Drop for RunLease {
    fn drop(&mut self) {
        if self.released {
            return;
        }

        let active_runs = Arc::clone(&self.active_runs);
        let session_id = self.session_id.clone();
        let lease_id = self.lease_id;
        let controller = self.controller.take();
        let done_tx = self.done_tx.take();
        let drain_notify = self.drain_notify.take();
        if let Some(controller) = &controller {
            controller.cancel("run owner dropped before completion");
        }

        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Some(controller) = controller {
                    while controller.terminal().is_none() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
                let mut active = active_runs.lock().await;
                if active
                    .get(&session_id)
                    .is_some_and(|run| run.lease_id == lease_id)
                {
                    active.remove(&session_id);
                }
                drop(active);
                if let Some(done_tx) = done_tx {
                    let _ = done_tx.send(true);
                }
                if let Some(notify) = drain_notify {
                    notify.notify_waiters();
                }
            });
            return;
        }

        // Outside a runtime there can be no detached async supervisor to wait
        // for. Non-agent work is safe to release synchronously; an attached
        // controller deliberately remains fail-closed in the active map.
        if controller.is_none() {
            if let Ok(mut active) = active_runs.try_lock() {
                if active
                    .get(&session_id)
                    .is_some_and(|run| run.lease_id == lease_id)
                {
                    active.remove(&session_id);
                }
                if let Some(done_tx) = done_tx {
                    let _ = done_tx.send(true);
                }
            }
            if let Some(notify) = drain_notify {
                notify.notify_waiters();
            }
        }
    }
}

#[derive(Default)]
pub(super) struct SessionHub {
    entries: Mutex<HashMap<String, SharedEntry>>,
    active_runs: Arc<Mutex<HashMap<String, ActiveRun>>>,
    next_lease_id: AtomicU64,
    /// Fast in-memory cache of cumulative token usage per session.  Backed by
    /// durable storage: every write also calls `session.write_usage()` so the
    /// values survive server restarts (reloaded from the session JSONL on
    /// reconnect).
    cumulative_usages: Mutex<HashMap<String, CumulativeUsageWire>>,
    /// Bounded per-session FIFO of WS runs that arrived while the session was
    /// busy. Replaces the old supersede-cancel contract: a busy session keeps
    /// its active run and takes the new prompt as the next queued entry.
    queued_runs: Mutex<HashMap<String, VecDeque<QueuedRun>>>,
    /// Per-session drain notify, created lazily alongside the queue and kept
    /// for the hub's lifetime (a Notify must outlive every lease that holds an
    /// `Arc` clone of it, or a later wakeup would be lost).
    drain_notifies: Mutex<HashMap<String, Arc<Notify>>>,
}

/// Upper bound of queued runs per session. The 17th Run is rejected with
/// `queue_full` instead of silently growing without limit.
pub(super) const MAX_QUEUED_RUNS: usize = 16;

/// One WS `Run` message parked while its session was busy. Carries every
/// field of the original message plus the project generation observed at
/// enqueue time; dispatch re-checks it so a queued prompt never executes
/// against a project the sender no longer sees.
#[derive(Clone)]
pub(super) struct QueuedRun {
    pub prompt: String,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub harness_mode: Option<nonoclaw_engine::settings::HarnessMode>,
    pub max_turns: Option<u32>,
    pub append_system_prompt: Option<String>,
    pub arguments: Option<String>,
    pub attachments: Option<Vec<super::protocol::AttachmentRef>>,
    pub project_generation: u64,
    pub operation_id: Option<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum QueueError {
    Full,
}

fn compact_work_label(value: &str) -> String {
    let mut text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        text = "后台任务".into();
    }
    const LIMIT: usize = 96;
    if text.chars().count() > LIMIT {
        text = text.chars().take(LIMIT).collect::<String>();
        text.push('…');
    }
    text
}

impl SessionHub {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Reserve the one active run/work slot for a session. Agent runs supply a
    /// controller so cancellation can propagate through provider/tool/child
    /// tasks; short non-agent work (currently manual compaction) passes None
    /// but still excludes concurrent mutation and project switching.
    pub(super) async fn try_acquire_run(
        &self,
        session_id: &str,
        controller: Option<RunController>,
    ) -> Result<RunLease, ()> {
        let mut active = self.active_runs.lock().await;
        if active.contains_key(session_id) {
            return Err(());
        }
        let lease_id = self.next_lease_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (done_tx, done) = watch::channel(false);
        let lease_controller = controller.clone();
        active.insert(
            session_id.to_string(),
            ActiveRun {
                lease_id,
                description: format!("会话 {}", session_id.chars().take(8).collect::<String>()),
                controller,
                pending_cancel: None,
                done,
            },
        );
        Ok(RunLease {
            active_runs: Arc::clone(&self.active_runs),
            session_id: session_id.to_string(),
            lease_id,
            controller: lease_controller,
            done_tx: Some(done_tx),
            drain_notify: Some(self.drain_notify_for(session_id).await),
            released: false,
        })
    }

    pub(super) async fn has_active_runs(&self) -> bool {
        self.active_run_count().await > 0
    }

    pub(super) async fn active_run_count(&self) -> usize {
        self.active_runs.lock().await.len()
    }

    /// Park a Run that arrived while its session was busy. Returns the new
    /// 1-based queue position, or `QueueError::Full` at the cap.
    pub(super) async fn queue_run(
        &self,
        session_id: &str,
        run: QueuedRun,
    ) -> Result<usize, QueueError> {
        let mut queues = self.queued_runs.lock().await;
        let queue = queues.entry(session_id.to_string()).or_default();
        if queue.len() >= MAX_QUEUED_RUNS {
            return Err(QueueError::Full);
        }
        queue.push_back(run);
        Ok(queue.len())
    }

    /// Take the next queued run for `session_id`. Single consumption: the
    /// entry leaves the queue here, so two drains never dispatch it twice.
    pub(super) async fn pop_queued(&self, session_id: &str) -> Option<QueuedRun> {
        let mut queues = self.queued_runs.lock().await;
        let run = queues.get_mut(session_id)?.pop_front();
        if queues.get(session_id).is_some_and(VecDeque::is_empty) {
            queues.remove(session_id);
        }
        run
    }

    /// Depth of `session_id`'s queue (None when it has no queue at all).
    pub(super) async fn queue_len(&self, session_id: &str) -> Option<usize> {
        self.queued_runs
            .lock()
            .await
            .get(session_id)
            .map(VecDeque::len)
    }

    /// Drop every pending run for `session_id` (project switch, session
    /// clear). Returns how many entries were discarded. The notify stays: a
    /// lease may still be holding an `Arc` to it and its `finish` must reach
    /// the next waiter registered after the clear.
    pub(super) async fn clear_queue(&self, session_id: &str) -> usize {
        self.queued_runs
            .lock()
            .await
            .remove(session_id)
            .map_or(0, |queue| queue.len())
    }

    /// The per-session drain notify. Callers that must not lose a wakeup
    /// register their waiter (`Notified::enable`) BEFORE checking the queue:
    /// `notify_waiters` stores nothing, so a wakeup that lands before the
    /// waiter exists would otherwise be lost forever.
    pub(super) async fn drain_notify_for(&self, session_id: &str) -> Arc<Notify> {
        Arc::clone(
            self.drain_notifies
                .lock()
                .await
                .entry(session_id.to_string())
                .or_default(),
        )
    }

    /// Called under the project transition lock. Reserve the writer slot
    /// before removing a prompt so a competing run cannot reorder the FIFO.
    pub(super) async fn next_dispatchable(
        &self,
        session_id: &str,
    ) -> Option<(RunLease, QueuedRun)> {
        let lease = self.try_acquire_run(session_id, None).await.ok()?;
        match self.pop_queued(session_id).await {
            Some(run) => Some((lease, run)),
            None => {
                lease.finish().await;
                None
            }
        }
    }

    pub(super) async fn cancel_run(&self, session_id: &str, reason: &str) -> CancelRunResult {
        // Stopping a run is also a user request to discard prompts that were
        // submitted while the run was busy. Otherwise the active run would
        // stop, its lease would drain, and every queued prompt would start in
        // turn, which makes the Stop button appear ineffective.
        self.clear_queue(session_id).await;
        let controller = {
            let mut active = self.active_runs.lock().await;
            let Some(run) = active.get_mut(session_id) else {
                return CancelRunResult::NotFound;
            };
            if run.controller.is_none() {
                run.pending_cancel = Some(reason.to_owned());
            }
            run.controller.clone()
        };
        let Some(controller) = controller else {
            return CancelRunResult::Cancelling;
        };
        controller.cancel(reason);
        CancelRunResult::Cancelling
    }

    pub(super) async fn cancel_run_and_wait(
        &self,
        session_id: &str,
        reason: &str,
    ) -> CancelRunResult {
        self.clear_queue(session_id).await;
        let (controller, mut done) = {
            let active = self.active_runs.lock().await;
            let Some(run) = active.get(session_id) else {
                return CancelRunResult::NotFound;
            };
            (run.controller.clone(), run.done.clone())
        };
        let Some(controller) = controller else {
            return CancelRunResult::NotCancellable;
        };
        controller.cancel(reason);
        if !*done.borrow() {
            match tokio::time::timeout(RUN_CANCEL_WAIT_TIMEOUT, done.changed()).await {
                Ok(Ok(())) if *done.borrow() => {}
                _ => return CancelRunResult::TimedOut,
            }
        }
        CancelRunResult::Cancelling
    }

    /// Cancel every active run and wait, bounded by the shared cancel-wait
    /// timeout, until their leases drain from the hub. Used by the project
    /// switch path after the user confirmed a `force` switch. Returns the
    /// number of runs that were still registered when the deadline hit.
    pub(super) async fn cancel_all_runs_and_wait(&self, reason: &str) -> Result<(), usize> {
        // The caller holds the transition gate. An explicit stop must also
        // discard parked prompts, even if the later VM flush needs a retry.
        self.queued_runs.lock().await.clear();
        let deadline = tokio::time::Instant::now() + RUN_CANCEL_WAIT_TIMEOUT;
        loop {
            let tasks: Vec<_> = self
                .active_runs
                .lock()
                .await
                .values()
                .map(|task| (task.controller.clone(), task.done.clone()))
                .collect();
            if tasks.is_empty() {
                return Ok(());
            }
            // Signal all sessions before waiting on any one slow task.
            for (controller, _) in &tasks {
                if let Some(controller) = controller {
                    controller.cancel(reason);
                }
            }
            for (_, mut done) in tasks {
                if !*done.borrow()
                    && tokio::time::timeout_at(deadline, done.changed())
                        .await
                        .is_err()
                {
                    let remaining = self.active_run_count().await;
                    return if remaining == 0 {
                        Ok(())
                    } else {
                        Err(remaining)
                    };
                }
            }
        }
    }

    pub(super) async fn register_existing(
        &self,
        service: &SessionService,
        cwd: &Path,
        session_id: &str,
        tx: &Tx,
    ) {
        {
            let mut entries = self.entries.lock().await;
            if let Some(entry) = entries.get_mut(session_id) {
                if !entry.peers.iter().any(|peer| Arc::ptr_eq(peer, tx)) {
                    entry.peers.push(tx.clone());
                }
                return;
            }
        }
        // Session loading may touch disk, so it happens outside the hub lock.
        let handle = resume_session(service, cwd, session_id).ok();
        let mut entries = self.entries.lock().await;
        if let Some(entry) = entries.get_mut(session_id) {
            if !entry.peers.iter().any(|peer| Arc::ptr_eq(peer, tx)) {
                entry.peers.push(tx.clone());
            }
        } else {
            entries.insert(
                session_id.to_string(),
                SharedEntry {
                    handle: Arc::new(Mutex::new(handle)),
                    peers: vec![tx.clone()],
                    feed: Default::default(),
                },
            );
        }
    }

    pub(super) async fn handle(&self, session_id: &str) -> Option<SharedHandle> {
        self.entries
            .lock()
            .await
            .get(session_id)
            .map(|entry| Arc::clone(&entry.handle))
    }

    pub(super) async fn move_registration(
        &self,
        previous_session_id: Option<&str>,
        handle: &SessionHandle,
        tx: &Tx,
    ) {
        let next_session_id = handle.session.id();
        if let Some(previous) = previous_session_id.filter(|id| *id != next_session_id) {
            self.disconnect(previous, tx).await;
        }
        let mut entries = self.entries.lock().await;
        if let Some(entry) = entries.get_mut(next_session_id) {
            if !entry.peers.iter().any(|peer| Arc::ptr_eq(peer, tx)) {
                entry.peers.push(tx.clone());
            }
        } else {
            entries.insert(
                next_session_id.to_string(),
                SharedEntry {
                    handle: Arc::new(Mutex::new(Some(handle.clone()))),
                    peers: vec![tx.clone()],
                    feed: Default::default(),
                },
            );
        }
    }

    pub(super) async fn sync(&self, session_id: &str, exclude: &Tx, redact: bool) {
        let (handle, peers) = {
            let entries = self.entries.lock().await;
            let Some(entry) = entries.get(session_id) else {
                return;
            };
            (Arc::clone(&entry.handle), entry.peers.clone())
        };
        let session = handle
            .lock()
            .await
            .as_ref()
            .map(|handle| handle.session.clone());
        let Some(session) = session else {
            return;
        };
        let Ok(snapshot) = session.snapshot().await else {
            return;
        };
        let message = messages_loaded(
            session_id,
            snapshot,
            self.cumulative_usage_json(session_id).await,
            redact,
        );
        let mut dead = Vec::new();
        for peer in peers {
            if Arc::ptr_eq(&peer, exclude) {
                continue;
            }
            if !send_msg_ok(&peer, &message).await {
                dead.push(peer);
            }
        }
        if !dead.is_empty() {
            let mut entries = self.entries.lock().await;
            if let Some(entry) = entries.get_mut(session_id) {
                entry
                    .peers
                    .retain(|peer| !dead.iter().any(|closed| Arc::ptr_eq(peer, closed)));
            }
        }
    }

    pub(super) async fn feed(&self, sid: &str) -> super::live::RunFeed {
        self.entries
            .lock()
            .await
            .get(sid)
            .map(|e| e.feed.clone())
            .unwrap_or_default()
    }
    pub(super) async fn prune(&self, sid: &str) {
        let mut entries = self.entries.lock().await;
        if entries.get(sid).is_some_and(|e| e.peers.is_empty())
            && !self.active_runs.lock().await.contains_key(sid)
            && self.queue_len(sid).await.is_none()
        {
            entries.remove(sid);
        }
    }
    pub(super) async fn disconnect(&self, sid: &str, tx: &Tx) {
        self.feed(sid).await.detach(tx).await;
        if let Some(entry) = self.entries.lock().await.get_mut(sid) {
            entry.peers.retain(|peer| !Arc::ptr_eq(peer, tx));
        }
        self.prune(sid).await;
    }
    // Done is sent before project refresh and lease release. Wait for only
    // that session's current lease, never a queued successor.
    pub(super) async fn wait_for_release(&self, sid: &str) -> bool {
        let done = self
            .active_runs
            .lock()
            .await
            .get(sid)
            .map(|run| run.done.clone());
        let Some(mut done) = done else { return true };
        let result =
            tokio::time::timeout(RUN_CANCEL_WAIT_TIMEOUT, done.wait_for(|finished| *finished))
                .await;
        matches!(result, Ok(Ok(_)))
    }

    /// A compact explanation for UI guards. Keep this in the server so every
    /// client sees the same global queue, including work from another tab.
    pub(super) async fn outstanding_summary(&self) -> Option<String> {
        let active = self.active_runs.lock().await;
        let queued = self.queued_runs.lock().await;
        let mut items = Vec::new();
        for run in active.values() {
            items.push(format!("执行中：{}", compact_work_label(&run.description)));
        }
        for (session_id, runs) in queued.iter() {
            let sid = session_id.chars().take(8).collect::<String>();
            for run in runs {
                items.push(format!(
                    "排队中：会话 {} · {}",
                    sid,
                    compact_work_label(&run.prompt)
                ));
            }
        }
        (!items.is_empty()).then(|| items.join("；"))
    }

    pub(super) async fn outstanding_count(&self) -> usize {
        self.active_run_count().await
            + self
                .queued_runs
                .lock()
                .await
                .values()
                .map(VecDeque::len)
                .sum::<usize>()
    }
    /// Accumulate real API token usage for a session (called when a run completes).
    /// Updates the in-memory cache and persists to the session JSONL file so the
    /// value survives server restarts.
    pub(super) async fn accumulate_usage(
        &self,
        session_id: &str,
        usage: &nonoclaw_core::Usage,
        format: nonoclaw_api::ApiFormat,
    ) {
        let usage = normalize_usage_to_anthropic_shape(usage, format);
        // 1. Update in-memory cache.
        let wire = {
            let mut cum = self.cumulative_usages.lock().await;
            let entry = cum
                .entry(session_id.to_string())
                .or_insert_with(|| CumulativeUsageWire {
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_creation_input_tokens: 0,
                    cache_read_input_tokens: 0,
                });
            entry.input_tokens += usage.input_tokens;
            entry.output_tokens += usage.output_tokens;
            entry.cache_creation_input_tokens += usage.cache_creation_input_tokens;
            entry.cache_read_input_tokens += usage.cache_read_input_tokens;
            entry.clone()
        };

        // 2. Persist to session file (best-effort – the in-memory cache is
        //    authoritative during this server session; the disk write ensures
        //    the next server session can recover from the snapshot).
        if let Some(handle) = self.handle(session_id).await {
            if let Some(session_handle) = handle.lock().await.as_ref() {
                if let Err(e) = session_handle.session.write_usage(&wire).await {
                    tracing::warn!(
                        session_id = %session_id,
                        error = %e,
                        "failed to persist cumulative usage to session file"
                    );
                }
            }
        }
    }

    /// Read the cumulative usage for a session, serialized for the WS protocol.
    /// Tries the in-memory cache first, then falls back to the session snapshot
    /// (handles server restart without active clients).
    pub(super) async fn cumulative_usage_json(&self, session_id: &str) -> serde_json::Value {
        // Fast path: in-memory cache.
        {
            let cum = self.cumulative_usages.lock().await;
            if let Some(wire) = cum.get(session_id) {
                return serde_json::to_value(wire).unwrap_or_default();
            }
        }
        // Fallback: read from session snapshot (survives server restart).
        if let Some(handle) = self.handle(session_id).await {
            if let Some(session_handle) = handle.lock().await.as_ref() {
                if let Ok(snapshot) = session_handle.session.snapshot().await {
                    if let Some(cu) = &snapshot.cumulative_usage {
                        // Seed the in-memory cache for subsequent fast reads.
                        let mut cum = self.cumulative_usages.lock().await;
                        cum.entry(session_id.to_string())
                            .or_insert_with(|| cu.clone());
                        return serde_json::to_value(cu).unwrap_or_default();
                    }
                }
            }
        }
        serde_json::json!({})
    }
}

pub(super) fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

pub(super) fn create_new_session(
    service: &SessionService,
    cwd: &Path,
    config: &ResolvedConfig,
) -> Option<SessionHandle> {
    service
        .create(
            cwd,
            nonoclaw_engine::new_session_id(),
            config.active_model.value.clone(),
        )
        .map(|session| SessionHandle { session })
        .map_err(|error| tracing::warn!(%error, "failed to create session actor"))
        .ok()
}

pub(super) fn resume_session(
    service: &SessionService,
    cwd: &Path,
    id: &str,
) -> Result<SessionHandle, String> {
    if !valid_session_id(id) {
        return Err(format!("invalid session id: {id}"));
    }
    service
        .resume(cwd, id)
        .map(|session| SessionHandle { session })
        .map_err(|error| format!("load failed: {error}"))
}

/// Usage dialect normalization lives in `nonoclaw_api`
/// (`normalize_usage_to_anthropic_shape`): the Anthropic three-bucket shape
/// the frontend expects, with OpenAI-style embedded cache tokens peeled out
/// of `input_tokens` so `base = input + read + write` counts the true prompt
/// exactly once (#43/#44). See that helper's docs for the rationale.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_reject_path_traversal() {
        assert!(valid_session_id("abc-123"));
        assert!(!valid_session_id("../abc"));
        assert!(!valid_session_id(""));
    }

    fn queued(id: &str) -> QueuedRun {
        QueuedRun {
            prompt: format!("prompt-{id}"),
            model: None,
            reasoning_effort: None,
            harness_mode: None,
            max_turns: None,
            append_system_prompt: None,
            arguments: None,
            attachments: None,
            project_generation: 7,
            operation_id: None,
        }
    }

    /// Await the per-session drain notification the way `connection.rs` does.
    async fn drain_waiter(hub: &SessionHub, session_id: &str) {
        hub.drain_notify_for(session_id).await.notified().await;
    }

    /// Bounded FIFO: enqueue reports 1-based positions, pops preserve order
    /// and consume exactly once, and the cap rejects the 17th entry.
    #[tokio::test]
    async fn queued_runs_fifo_order_cap_and_single_consumption() {
        let hub = SessionHub::new();
        assert_eq!(hub.queue_run("s1", queued("a")).await, Ok(1));
        assert_eq!(hub.queue_run("s1", queued("b")).await, Ok(2));
        for i in 3..=MAX_QUEUED_RUNS {
            let id = format!("q{i}");
            assert_eq!(hub.queue_run("s1", queued(&id)).await, Ok(i));
        }
        assert_eq!(
            hub.queue_run("s1", queued("overflow")).await,
            Err(QueueError::Full),
            "the 17th run must be rejected"
        );
        let popped = hub.pop_queued("s1").await.expect("non-empty queue");
        assert_eq!(popped.prompt, "prompt-a", "FIFO order");
        let popped = hub.pop_queued("s1").await.expect("non-empty queue");
        assert_eq!(popped.prompt, "prompt-b", "FIFO order");
        assert!(hub.pop_queued("missing").await.is_none());
    }

    #[tokio::test]
    async fn explicit_stop_also_drops_waiting_work() {
        let hub = SessionHub::new();
        hub.queue_run("s1", queued("a")).await.unwrap();
        assert_eq!(hub.outstanding_count().await, 1);
        hub.cancel_all_runs_and_wait("shutdown").await.unwrap();
        assert_eq!(hub.outstanding_count().await, 0);
    }

    #[tokio::test]
    async fn stopping_active_run_drops_queued_successors() {
        let hub = SessionHub::new();
        let controller = RunController::new(nonoclaw_engine::RunContext::new(
            "s1",
            "/fixture".into(),
            "model",
            Default::default(),
        ));
        let lease = hub
            .try_acquire_run("s1", Some(controller.clone()))
            .await
            .unwrap();
        hub.queue_run("s1", queued("a")).await.unwrap();
        hub.queue_run("s1", queued("b")).await.unwrap();

        assert_eq!(
            hub.cancel_run("s1", "user requested cancellation").await,
            CancelRunResult::Cancelling
        );
        assert_eq!(hub.queue_len("s1").await, None);
        assert_eq!(
            controller.context().cancellation_reason().as_deref(),
            Some("user requested cancellation")
        );
        lease.finish().await;
    }

    #[tokio::test]
    async fn stop_during_run_startup_is_applied_when_controller_attaches() {
        let hub = SessionHub::new();
        let mut lease = hub.try_acquire_run("s1", None).await.unwrap();
        assert_eq!(
            hub.cancel_run("s1", "user requested cancellation").await,
            CancelRunResult::Cancelling
        );
        let controller = RunController::new(nonoclaw_engine::RunContext::new(
            "s1",
            "/fixture".into(),
            "model",
            Default::default(),
        ));
        lease.set_controller(controller.clone()).await.unwrap();
        assert!(controller.context().cancel.is_cancelled());
        assert_eq!(
            controller.context().cancellation_reason().as_deref(),
            Some("user requested cancellation")
        );
        lease.finish().await;
    }

    #[tokio::test]
    async fn clear_queue_drops_every_pending_run() {
        let hub = SessionHub::new();
        hub.queue_run("s1", queued("a")).await.unwrap();
        hub.queue_run("s1", queued("b")).await.unwrap();
        assert_eq!(hub.clear_queue("s1").await, 2);
        assert!(hub.pop_queued("s1").await.is_none());
        assert_eq!(hub.clear_queue("s1").await, 0, "clearing twice is a no-op");
    }

    #[tokio::test]
    async fn project_switch_signals_every_session_before_waiting_for_release() {
        let hub = SessionHub::new();
        let mut runs = Vec::new();
        for id in ["first", "second"] {
            let controller = RunController::new(nonoclaw_engine::RunContext::new(
                id,
                "/fixture".into(),
                "model",
                Default::default(),
            ));
            let lease = hub
                .try_acquire_run(id, Some(controller.clone()))
                .await
                .unwrap();
            runs.push((controller, lease));
        }
        assert_eq!(hub.active_run_count().await, 2);
        let cancel = hub.cancel_all_runs_and_wait("switching projects");
        tokio::pin!(cancel);
        tokio::select! {
            biased;
            _ = &mut cancel => panic!("switch must wait for release"),
            _ = tokio::task::yield_now() => {}
        }
        for (controller, lease) in runs {
            assert_eq!(
                controller.context().cancellation_reason().as_deref(),
                Some("switching projects")
            );
            lease.finish().await;
        }
        assert_eq!(cancel.await, Ok(()));
        assert!(!hub.has_active_runs().await);
    }

    #[tokio::test]
    async fn delivery_waits_for_lease_release_without_cancelling_other_runs() {
        let hub = SessionHub::new();
        let lease = hub.try_acquire_run("s1", None).await.unwrap();
        let other = hub.try_acquire_run("s2", None).await.unwrap();
        let wait = hub.wait_for_release("s1");
        tokio::pin!(wait);
        assert!(tokio::time::timeout(Duration::from_millis(10), &mut wait)
            .await
            .is_err());
        lease.finish().await;
        assert!(wait.await);
        assert_eq!(hub.outstanding_count().await, 1);
        other.finish().await;
        assert!(hub.wait_for_release("s1").await);
    }

    /// A finished run must wake the drain path exactly once per completion.
    #[tokio::test]
    async fn finish_notifies_the_drain_path() {
        let hub = SessionHub::new();
        let lease = hub.try_acquire_run("s1", None).await.unwrap();
        let waiter = drain_waiter(&hub, "s1");
        tokio::spawn(async move {
            lease.finish().await;
        });
        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("finish must trigger the drain notification");
    }

    /// The wakeup is scoped to the finished run's session: a connection
    /// waiting on another session's queue must not be woken (and must not be
    /// able to consume the wakeup meant for the finished session).
    #[tokio::test]
    async fn finish_wakes_only_the_finished_session() {
        let hub = std::sync::Arc::new(SessionHub::new());
        let lease = hub.try_acquire_run("s1", None).await.unwrap();

        let other = {
            let hub = std::sync::Arc::clone(&hub);
            tokio::spawn(async move {
                tokio::time::timeout(Duration::from_millis(200), drain_waiter(&hub, "s2"))
                    .await
                    .is_err()
            })
        };

        let own = {
            let hub = std::sync::Arc::clone(&hub);
            tokio::spawn(async move {
                tokio::time::timeout(Duration::from_secs(2), drain_waiter(&hub, "s1"))
                    .await
                    .is_ok()
            })
        };

        tokio::task::yield_now().await;
        lease.finish().await;
        assert!(own.await.unwrap(), "s1 waiter must be woken");
        assert!(other.await.unwrap(), "s2 waiter must stay asleep");
    }

    /// An aborted run releases its slot through Drop's supervisor; the queued
    /// successor must still be woken or the queue stalls forever.
    #[tokio::test]
    async fn dropped_lease_still_notifies_the_drain_path() {
        let hub = SessionHub::new();
        let waiter = drain_waiter(&hub, "s1");
        {
            let lease = hub.try_acquire_run("s1", None).await.unwrap();
            drop(lease);
        }
        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("a dropped lease must trigger the drain notification");
    }

    /// `next_dispatchable` keeps FIFO order by popping only when the session
    /// slot is free: while the predecessor run is still active the queue is
    /// untouched, and once it finishes the head comes out exactly once.
    #[tokio::test]
    async fn next_dispatchable_waits_for_an_idle_slot() {
        let hub = SessionHub::new();
        let lease = hub.try_acquire_run("s1", None).await.unwrap();
        hub.queue_run("s1", queued("a")).await.unwrap();
        hub.queue_run("s1", queued("b")).await.unwrap();

        assert!(
            hub.next_dispatchable("s1").await.is_none(),
            "must not pop while the session is busy"
        );
        assert_eq!(
            hub.queue_len("s1").await,
            Some(2),
            "the busy check must leave the queue intact"
        );

        lease.finish().await;
        let (successor, first) = hub.next_dispatchable("s1").await.unwrap();
        assert_eq!(first.prompt, "prompt-a", "FIFO head must dispatch first");

        // The dispatching path acquires the slot before draining again; with
        // the successor run active the remaining entry must stay parked.

        assert!(
            hub.next_dispatchable("s1").await.is_none(),
            "must not pop while the dispatched successor holds the slot"
        );
        assert_eq!(hub.queue_len("s1").await, Some(1));
        successor.finish().await;
        let (_lease, second) = hub.next_dispatchable("s1").await.unwrap();
        assert_eq!(second.prompt, "prompt-b", "remaining entry dispatches next");
        assert_eq!(
            hub.queue_len("s1").await,
            None,
            "queue is cleaned when empty"
        );
    }

    #[test]
    fn openai_usage_is_split_into_anthropic_three_bucket_shape() {
        // OpenAI dialect: prompt_tokens=1000 with 700 already cached. The
        // embedded cache must be peeled out into the sibling buckets so the
        // frontend's `base = input + read + write` doesn't double-count it
        // (raw passthrough would give base = 1000 + 700 = 1700, an inflated
        // denominator that under-reports the hit rate).
        let raw = nonoclaw_core::Usage {
            input_tokens: 1000,
            output_tokens: 5,
            cache_read_input_tokens: 700,
            cache_creation_input_tokens: 0,
        };
        let normalized = normalize_usage_to_anthropic_shape(&raw, nonoclaw_api::ApiFormat::OpenAI);
        assert_eq!(normalized.input_tokens, 300, "uncached remainder");
        assert_eq!(normalized.cache_read_input_tokens, 700);
        assert_eq!(normalized.cache_creation_input_tokens, 0);
        assert_eq!(normalized.output_tokens, 5);
    }

    #[test]
    fn anthropic_usage_passes_through_unchanged() {
        let raw = nonoclaw_core::Usage {
            input_tokens: 300,
            output_tokens: 5,
            cache_read_input_tokens: 700,
            cache_creation_input_tokens: 100,
        };
        let normalized =
            normalize_usage_to_anthropic_shape(&raw, nonoclaw_api::ApiFormat::Anthropic);
        assert_eq!(normalized.input_tokens, 300, "already excludes siblings");
        assert_eq!(normalized.cache_read_input_tokens, 700);
        assert_eq!(normalized.cache_creation_input_tokens, 100);
    }
}
