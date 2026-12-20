//! Only the HTTP backend owns desktop VM lifetime. Reconnecting a browser
//! or closing one WebSocket must not stop the current project.
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use nonoclaw_tools::vm;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::connection::AppState;
use super::project_context::ProjectContext;

#[derive(Default)]
pub(super) struct VmLifecycle {
    active: Mutex<Option<PathBuf>>,
}

impl VmLifecycle {
    // Caller holds the project transition gate. Wait for any in-flight
    // prewarm and retire the old guest before new tools can claim its name.
    pub(super) async fn switch(&self, state: &AppState, next: Arc<ProjectContext>) {
        let mut active = self.active.lock().await;
        if active
            .as_ref()
            .is_some_and(|old| !vm::same_dir(old, next.cwd()))
        {
            if let Some(old) = active.take() {
                vm::release_project_vms(&old).await;
            }
        }
        state.projects.replace(next);
    }

    pub(super) async fn watch(state: Arc<AppState>, stop: CancellationToken) {
        let (_, mut changes) = state.projects.snapshot_and_subscribe();
        loop {
            {
                // Read the newest target inside the same lock as switch.
                let mut active = state.vm_lifecycle.active.lock().await;
                if stop.is_cancelled() {
                    if let Some(old) = active.take() {
                        vm::release_project_vms(&old).await;
                    }
                    return;
                }
                match (active.as_ref(), vm::vm_mode()) {
                    (None, true) => {
                        let cwd = state.projects.snapshot().cwd().to_owned();
                        vm::prewarm_default(&cwd).await;
                        vm::desktop_sync(&cwd, false).await;
                        *active = Some(cwd);
                    }
                    (Some(cwd), true) => vm::desktop_sync(cwd, false).await,
                    (Some(old), false) if !state.session_hub.has_active_runs().await => {
                        vm::release_project_vms(old).await;
                        *active = None;
                    }
                    _ => {}
                }
            }
            tokio::select! {
                _ = stop.cancelled() => {},
                _ = changes.changed() => {},
                // Electron preferences and external editors write settings directly.
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            }
        }
    }
}

pub(super) async fn shutdown_signal() -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = terminate.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    {
        if std::env::var_os("NONOCLAW_DESKTOP_PIPE").is_some() {
            use tokio::io::AsyncReadExt;
            let mut byte = [0u8];
            tokio::io::stdin().read(&mut byte).await?;
            return Ok(());
        }
        tokio::signal::ctrl_c().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve_http::connection::upload_exploration_state;

    #[tokio::test]
    async fn switch_waits_for_prewarm_and_notifies_latest_project() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path();
        let config = Arc::new(nonoclaw_engine::load_resolved_config(
            cwd,
            Some(&cwd.join("settings.json")),
            None,
        ));
        let state = upload_exploration_state(cwd.to_owned(), config, cwd.join("uploads"));
        let (_, mut changes) = state.projects.snapshot_and_subscribe();
        let next = Arc::new(ProjectContext::new(
            2,
            cwd.join("next"),
            Arc::clone(state.project().config()),
            Arc::clone(state.project().skills_manager()),
            cwd.join("uploads"),
        ));
        let guard = state.vm_lifecycle.active.lock().await;
        let pending = state.vm_lifecycle.switch(&state, next);
        tokio::pin!(pending);
        assert!(futures::poll!(&mut pending).is_pending());
        assert_eq!(state.project().cwd(), cwd);
        drop(guard);
        pending.await;
        assert!(changes.has_changed().unwrap());
        assert_eq!(*changes.borrow_and_update(), 2);
        assert_eq!(state.project().cwd(), cwd.join("next"));
    }
}
