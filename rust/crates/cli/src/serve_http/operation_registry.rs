//! Server-authoritative lifecycle records for long-running Web UI operations.
//!
//! Records are intentionally small and redacted. They describe lifecycle state,
//! never prompts, tool input, credentials, or command output.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};
use uuid::Uuid;

const MAX_HISTORY: usize = 256;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct OperationRecord {
    pub id: String,
    pub project_root: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub kind: String,
    pub status: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub started_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(skip)]
    retry_key: Option<String>,
    pub retryable: bool,
}

/// A durable representation kept on disk. `retry_key` is intentionally not
/// part of the WebSocket wire shape, but retaining it here lets an operation
/// that was persisted before a restart remain idempotent while it is rebuilt.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PersistedRecord {
    id: String,
    project_root: String,
    session_id: Option<String>,
    kind: String,
    status: String,
    label: String,
    detail: Option<String>,
    started_at_ms: u64,
    updated_at_ms: u64,
    retry_key: Option<String>,
    retryable: bool,
}

impl From<&OperationRecord> for PersistedRecord {
    fn from(record: &OperationRecord) -> Self {
        Self {
            id: record.id.clone(),
            project_root: record.project_root.clone(),
            session_id: record.session_id.clone(),
            kind: record.kind.clone(),
            status: record.status.clone(),
            label: record.label.clone(),
            detail: record.detail.clone(),
            started_at_ms: record.started_at_ms,
            updated_at_ms: record.updated_at_ms,
            retry_key: record.retry_key.clone(),
            retryable: record.retryable,
        }
    }
}

impl From<PersistedRecord> for OperationRecord {
    fn from(record: PersistedRecord) -> Self {
        Self {
            id: record.id,
            project_root: record.project_root,
            session_id: record.session_id,
            kind: record.kind,
            status: record.status,
            label: record.label,
            detail: record.detail,
            started_at_ms: record.started_at_ms,
            updated_at_ms: record.updated_at_ms,
            retry_key: record.retry_key,
            retryable: record.retryable,
        }
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct PersistedState {
    history: Vec<PersistedRecord>,
    active: Vec<PersistedRecord>,
}

#[derive(Debug, Clone)]
pub(super) struct OperationUpdate {
    pub record: OperationRecord,
}

#[derive(Default)]
struct State {
    active: HashMap<String, OperationRecord>,
    history: VecDeque<OperationRecord>,
    by_retry_key: HashMap<String, String>,
}

fn retry_identity(project_root: &str, session_id: Option<&str>, retry_key: &str) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{}",
        project_root,
        session_id.unwrap_or_default(),
        retry_key
    )
}

#[derive(Clone)]
pub(super) struct OperationRegistry {
    state: Arc<Mutex<State>>,
    updates: broadcast::Sender<OperationUpdate>,
    persistence_path: Option<Arc<PathBuf>>,
    persistence_lock: Arc<Mutex<()>>,
}

impl Default for OperationRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl OperationRegistry {
    pub(super) fn new() -> Self {
        let path =
            nonoclaw_core::nonoclaw_data_dir().map(|dir| dir.join("operation_registry.json"));
        Self::new_with_path(path)
    }

    fn new_with_path(path: Option<PathBuf>) -> Self {
        let (updates, _) = broadcast::channel(128);
        let registry = Self {
            state: Arc::new(Mutex::new(State::default())),
            updates,
            persistence_path: path.map(Arc::new),
            persistence_lock: Arc::new(Mutex::new(())),
        };
        registry.load_persisted();
        registry
    }

    pub(super) fn subscribe(&self) -> broadcast::Receiver<OperationUpdate> {
        self.updates.subscribe()
    }

    fn load_persisted(&self) {
        let Some(path) = self.persistence_path.as_deref() else {
            return;
        };
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let Ok(mut persisted) = serde_json::from_slice::<PersistedState>(&bytes) else {
            tracing::warn!(path = %path.display(), "operation registry persistence is invalid");
            return;
        };
        let mut state = State::default();
        state.history = persisted
            .history
            .drain(..)
            .map(OperationRecord::from)
            .collect();
        // No process survived these active operations. Keep a durable audit
        // record, but never resurrect a task as executable/active.
        for mut record in persisted.active.drain(..).map(OperationRecord::from) {
            record.status = "info".into();
            record.label = "上次服务未确认".into();
            record.detail = Some("服务重启前任务状态未确认".into());
            state.history.push_front(record);
        }
        while state.history.len() > MAX_HISTORY {
            state.history.pop_back();
        }
        for record in &state.history {
            if let Some(key) = record.retry_key.as_deref() {
                state.by_retry_key.insert(
                    retry_identity(&record.project_root, record.session_id.as_deref(), key),
                    record.id.clone(),
                );
            }
        }
        // Construction happens before the registry is shared, so no other
        // task can observe this mutex. `try_lock` keeps startup non-blocking.
        if let Ok(mut target) = self.state.try_lock() {
            *target = state;
        }
    }

    async fn persist(&self) {
        let Some(path) = self.persistence_path.as_deref() else {
            return;
        };
        let _write_guard = self.persistence_lock.lock().await;
        let (history, active) = {
            let state = self.state.lock().await;
            (
                state
                    .history
                    .iter()
                    .map(PersistedRecord::from)
                    .collect::<Vec<_>>(),
                state
                    .active
                    .values()
                    .map(PersistedRecord::from)
                    .collect::<Vec<_>>(),
            )
        };
        let payload = match serde_json::to_vec_pretty(&PersistedState { history, active }) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::warn!(?error, "failed to serialize operation registry");
                return;
            }
        };
        let temp = path.with_file_name(format!(
            ".{}.{}.tmp",
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("operation_registry"),
            Uuid::new_v4()
        ));
        if let Some(parent) = path.parent() {
            if let Err(error) = std::fs::create_dir_all(parent) {
                tracing::warn!(?error, "failed to create operation registry directory");
                return;
            }
        }
        if let Err(error) =
            std::fs::write(&temp, payload).and_then(|_| std::fs::rename(&temp, path))
        {
            tracing::warn!(?error, path = %path.display(), "failed to persist operation registry");
            let _ = std::fs::remove_file(&temp);
            return;
        }
        #[cfg(unix)]
        if let Err(error) =
            std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        {
            tracing::warn!(?error, path = %path.display(), "failed to restrict operation registry permissions");
        }
    }

    pub(super) async fn start(
        &self,
        project_root: impl Into<String>,
        session_id: Option<String>,
        kind: impl Into<String>,
        label: impl Into<String>,
        now_ms: u64,
        retry_key: Option<String>,
        retryable: bool,
    ) -> OperationRecord {
        let project_root = project_root.into();
        let mut state = self.state.lock().await;
        if let Some(key) = retry_key.as_deref() {
            let identity = retry_identity(&project_root, session_id.as_deref(), key);
            if let Some(existing_id) = state.by_retry_key.get(&identity) {
                if let Some(existing) = state.active.get(existing_id) {
                    return existing.clone();
                }
            }
        }
        let record = OperationRecord {
            id: Uuid::new_v4().to_string(),
            project_root,
            session_id,
            kind: kind.into(),
            status: "active".into(),
            label: label.into(),
            detail: None,
            started_at_ms: now_ms,
            updated_at_ms: now_ms,
            retry_key: retry_key.clone(),
            retryable,
        };
        if let Some(key) = retry_key {
            state.by_retry_key.insert(
                retry_identity(&record.project_root, record.session_id.as_deref(), &key),
                record.id.clone(),
            );
        }
        state.active.insert(record.id.clone(), record.clone());
        drop(state);
        self.persist().await;
        let _ = self.updates.send(OperationUpdate {
            record: record.clone(),
        });
        record
    }

    pub(super) async fn find_retry(
        &self,
        retry_key: &str,
        project_root: &str,
        session_id: Option<&str>,
    ) -> Option<OperationRecord> {
        let state = self.state.lock().await;
        let id = state
            .by_retry_key
            .get(&retry_identity(project_root, session_id, retry_key))?;
        let record = state
            .active
            .get(id)
            .cloned()
            .or_else(|| state.history.iter().find(|item| &item.id == id).cloned())?;
        Some(record)
    }

    pub(super) async fn update(
        &self,
        id: &str,
        status: &str,
        detail: Option<String>,
        now_ms: u64,
    ) -> Option<OperationRecord> {
        let mut state = self.state.lock().await;
        let record = state.active.get_mut(id)?;
        record.status = status.to_string();
        record.detail = detail;
        record.updated_at_ms = now_ms;
        let result = record.clone();
        drop(state);
        self.persist().await;
        let _ = self.updates.send(OperationUpdate {
            record: result.clone(),
        });
        Some(result)
    }

    pub(super) async fn finish(
        &self,
        id: &str,
        status: &str,
        detail: Option<String>,
        now_ms: u64,
    ) -> Option<OperationRecord> {
        let mut state = self.state.lock().await;
        let mut record = state.active.remove(id)?;
        if let Some(key) = record.retry_key.as_deref() {
            let identity = retry_identity(&record.project_root, record.session_id.as_deref(), key);
            if state.by_retry_key.get(&identity).map(String::as_str) == Some(id) {
                state.by_retry_key.remove(&identity);
            }
        }
        record.status = status.to_string();
        record.detail = detail;
        record.updated_at_ms = now_ms;
        state.history.push_front(record.clone());
        while state.history.len() > MAX_HISTORY {
            state.history.pop_back();
        }
        let result = record;
        drop(state);
        self.persist().await;
        let _ = self.updates.send(OperationUpdate {
            record: result.clone(),
        });
        Some(result)
    }

    pub(super) async fn snapshot(
        &self,
        project_root: &str,
        session_id: Option<&str>,
        limit: usize,
    ) -> Vec<OperationRecord> {
        let state = self.state.lock().await;
        let matches = |item: &OperationRecord| {
            item.project_root == project_root
                && session_id.is_none_or(|sid| item.session_id.as_deref() == Some(sid))
        };
        let mut records = state
            .active
            .values()
            .filter(|item| matches(item))
            .cloned()
            .collect::<Vec<_>>();
        records.extend(state.history.iter().filter(|item| matches(item)).cloned());
        records.sort_by(|left, right| {
            right
                .updated_at_ms
                .cmp(&left.updated_at_ms)
                .then_with(|| right.id.cmp(&left.id))
        });
        records.truncate(limit.clamp(1, 100));
        records
    }

    pub(super) async fn page(
        &self,
        project_root: &str,
        session_id: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
    ) -> (Vec<OperationRecord>, Option<String>) {
        let all = self.snapshot(project_root, session_id, MAX_HISTORY).await;
        let start = cursor
            .and_then(parse_cursor)
            .map(|(updated, id)| {
                all.iter()
                    .position(|item| {
                        item.updated_at_ms < updated
                            || (item.updated_at_ms == updated && item.id.as_str() < id.as_str())
                    })
                    .unwrap_or(all.len())
            })
            .unwrap_or(0);
        let end = (start + limit.clamp(1, 100)).min(all.len());
        let next = (end < all.len() && end > start).then(|| format_cursor(&all[end - 1]));
        (all[start..end].to_vec(), next)
    }

    /// Compatibility path for clients released before stable cursors. New
    /// responses still return a cursor, so the client naturally upgrades on
    /// its next request.
    pub(super) async fn page_offset(
        &self,
        project_root: &str,
        session_id: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> (Vec<OperationRecord>, Option<String>) {
        let all = self.snapshot(project_root, session_id, MAX_HISTORY).await;
        let start = offset.min(all.len());
        let end = (start + limit.clamp(1, 100)).min(all.len());
        let next = (end < all.len()).then(|| format_cursor(&all[end - 1]));
        (all[start..end].to_vec(), next)
    }

    #[cfg(test)]
    pub(super) async fn active_count(&self) -> usize {
        self.state.lock().await.active.len()
    }
}

fn format_cursor(record: &OperationRecord) -> String {
    format!("{}:{}", record.updated_at_ms, record.id)
}

fn parse_cursor(value: &str) -> Option<(u64, String)> {
    let (timestamp, id) = value.split_once(':')?;
    Some((timestamp.parse().ok()?, id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn retry_key_is_idempotent_and_terminal_records_are_pageable() {
        let registry = OperationRegistry::new_with_path(None);
        let first = registry
            .start(
                "/a",
                Some("s".into()),
                "git",
                "refresh",
                1,
                Some("req-1".into()),
                true,
            )
            .await;
        let duplicate = registry
            .start(
                "/a",
                Some("s".into()),
                "git",
                "refresh",
                2,
                Some("req-1".into()),
                true,
            )
            .await;
        assert_eq!(first.id, duplicate.id);
        assert_eq!(registry.active_count().await, 1);
        let done = registry
            .finish(&first.id, "success", None, 3)
            .await
            .unwrap();
        assert_eq!(done.status, "success");
        let (page, next) = registry.page("/a", Some("s"), None, 1).await;
        assert_eq!(page.len(), 1);
        assert!(next.is_none());
        let retry = registry
            .start(
                "/a",
                Some("s".into()),
                "git",
                "retry",
                4,
                Some("req-1".into()),
                true,
            )
            .await;
        assert_ne!(retry.id, first.id, "terminal operations must be retryable");
        let other_project = registry
            .start(
                "/b",
                Some("s".into()),
                "git",
                "other",
                5,
                Some("req-2".into()),
                true,
            )
            .await;
        assert!(registry
            .find_retry("req-2", "/a", Some("s"))
            .await
            .is_none());
        assert_eq!(
            registry
                .find_retry("req-2", "/b", Some("s"))
                .await
                .unwrap()
                .id,
            other_project.id
        );
    }

    #[tokio::test]
    async fn snapshots_are_isolated_by_project_and_session() {
        let registry = OperationRegistry::new_with_path(None);
        registry
            .start("/a", Some("one".into()), "vm", "A", 1, None, false)
            .await;
        registry
            .start("/a", Some("two".into()), "git", "B", 2, None, false)
            .await;
        registry
            .start("/b", Some("one".into()), "run", "C", 3, None, false)
            .await;
        assert_eq!(registry.snapshot("/a", Some("one"), 10).await.len(), 1);
        assert_eq!(registry.snapshot("/a", None, 10).await.len(), 2);
    }

    #[tokio::test]
    async fn persistence_recovers_history_and_marks_interrupted_active_work() {
        let path = std::env::temp_dir().join(format!(
            "nonoclaw-operation-registry-{}.json",
            Uuid::new_v4()
        ));
        let registry = OperationRegistry::new_with_path(Some(path.clone()));
        let finished = registry
            .start("/a", Some("s".into()), "git", "done", 1, None, true)
            .await;
        registry
            .finish(&finished.id, "success", Some("ok".into()), 2)
            .await;
        registry
            .start("/a", Some("s".into()), "run", "running", 3, None, false)
            .await;
        drop(registry);

        let restored = OperationRegistry::new_with_path(Some(path.clone()));
        let records = restored.snapshot("/a", Some("s"), 10).await;
        assert_eq!(records.len(), 2);
        assert!(records.iter().any(|item| item.status == "success"));
        assert!(records.iter().any(|item| item.label == "上次服务未确认"));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn cursor_pagination_is_stable_when_records_share_a_timestamp() {
        let registry = OperationRegistry::new_with_path(None);
        for (id, label) in [("a", "first"), ("b", "second"), ("c", "third")] {
            let record = registry
                .start("/a", None, "git", label, 10, Some(id.into()), true)
                .await;
            registry.finish(&record.id, "success", None, 10).await;
        }
        let (first, cursor) = registry.page("/a", None, None, 2).await;
        assert_eq!(first.len(), 2);
        let cursor = cursor.expect("a second page should exist");
        let (second, next) = registry.page("/a", None, Some(&cursor), 2).await;
        assert_eq!(second.len(), 1);
        assert!(next.is_none());
        assert!(first
            .iter()
            .all(|left| second.iter().all(|right| left.id != right.id)));
    }

    #[tokio::test]
    async fn lifecycle_updates_are_broadcast_to_multiple_clients() {
        let registry = OperationRegistry::new_with_path(None);
        let mut first = registry.subscribe();
        let mut second = registry.subscribe();
        let record = registry
            .start("/a", Some("s".into()), "git", "refresh", 1, None, true)
            .await;
        assert_eq!(first.recv().await.unwrap().record.id, record.id);
        assert_eq!(second.recv().await.unwrap().record.id, record.id);
        registry.finish(&record.id, "success", None, 2).await;
        assert_eq!(first.recv().await.unwrap().record.status, "success");
        assert_eq!(second.recv().await.unwrap().record.status, "success");
    }
}
