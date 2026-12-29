//! Server-authoritative lifecycle records for long-running Web UI operations.
//!
//! Records are intentionally small and redacted. They describe lifecycle state,
//! never prompts, tool input, credentials, or command output.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

const MAX_HISTORY: usize = 256;

#[derive(Debug, Clone, serde::Serialize)]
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

#[derive(Clone, Default)]
pub(super) struct OperationRegistry {
    state: Arc<Mutex<State>>,
}

impl OperationRegistry {
    pub(super) fn new() -> Self {
        Self::default()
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
        Some(record.clone())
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
        Some(record)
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
        offset: usize,
        limit: usize,
    ) -> (Vec<OperationRecord>, Option<usize>) {
        let all = self.snapshot(project_root, session_id, MAX_HISTORY).await;
        let start = offset.min(all.len());
        let end = (start + limit.clamp(1, 100)).min(all.len());
        let next = (end < all.len()).then_some(end);
        (all[start..end].to_vec(), next)
    }

    #[cfg(test)]
    pub(super) async fn active_count(&self) -> usize {
        self.state.lock().await.active.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn retry_key_is_idempotent_and_terminal_records_are_pageable() {
        let registry = OperationRegistry::new();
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
        let (page, next) = registry.page("/a", Some("s"), 0, 1).await;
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
        let registry = OperationRegistry::new();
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
}
