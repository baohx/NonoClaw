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
    pub(super) async fn switch(
        &self,
        state: &AppState,
        next: Arc<ProjectContext>,
        force: bool,
    ) -> anyhow::Result<()> {
        let mut active = self.active.lock().await;
        let old = state.cwd();
        if !vm::same_dir(&old, next.cwd()) {
            vm::release_project_vms(&old, force).await?;
            *active = None;
        }
        state.projects.replace(next);
        Ok(())
    }

    pub(super) async fn shutdown(
        &self,
        state: &AppState,
        stop: &CancellationToken,
        force: bool,
    ) -> anyhow::Result<tokio::sync::OwnedMutexGuard<()>> {
        let transition = state.projects.lock_transition().await;
        self.shutdown_locked(state, stop, force, transition).await
    }

    async fn shutdown_locked(
        &self,
        state: &AppState,
        stop: &CancellationToken,
        force: bool,
        transition: tokio::sync::OwnedMutexGuard<()>,
    ) -> anyhow::Result<tokio::sync::OwnedMutexGuard<()>> {
        if let Err(count) = state
            .session_hub
            .cancel_all_runs_and_wait("server shutdown")
            .await
        {
            if !force {
                anyhow::bail!("{count} runs have not stopped");
            }
        }
        let mut active = self.active.lock().await;
        if let Err(error) = vm::release_project_vms(&state.cwd(), force).await {
            if !force {
                return Err(error);
            }
            tracing::error!(%error, "forced shutdown with incomplete VM cleanup");
            let dir = vm::backend::instance_dir(&state.cwd(), "default");
            if !vm::backend::is_native(&state.cwd()) && dir.is_dir() {
                if let Err(err) = std::fs::File::options()
                    .create(true)
                    .append(true)
                    .open(dir.join("sync-pending"))
                    .and_then(|file| file.sync_all())
                {
                    tracing::error!(%err, "could not preserve VM recovery marker");
                }
            }
        }
        *active = None;
        stop.cancel();
        Ok(transition)
    }

    pub(super) async fn watch(state: Arc<AppState>, stop: CancellationToken) {
        let (_, mut changes) = state.projects.snapshot_and_subscribe();
        loop {
            {
                // Read the newest target inside the same lock as switch.
                let mut active = state.vm_lifecycle.active.lock().await;
                if stop.is_cancelled() {
                    return;
                }
                match (active.as_ref(), vm::backend::vm_mode_for(&state.cwd())) {
                    (None, true) if !state.session_hub.has_active_runs().await => {
                        let cwd = state.projects.snapshot().cwd().to_owned();
                        vm::prewarm_default(&cwd).await;
                        vm::desktop_sync(&cwd).await;
                        *active = Some(cwd);
                    }
                    (Some(cwd), true) => vm::desktop_sync(cwd).await,
                    (Some(old), false) if !state.session_hub.has_active_runs().await => {
                        match vm::release_project_vms(old, false).await {
                            Ok(()) => *active = None,
                            Err(error) => tracing::warn!(%error, "VM release pending"),
                        }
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

pub(super) async fn wait_for_shutdown(
    state: &AppState,
    stop: &CancellationToken,
) -> anyhow::Result<tokio::sync::OwnedMutexGuard<()>> {
    let desktop = std::env::var_os("NONOCLAW_DESKTOP_PIPE").is_some();
    let (tx, mut requests) = tokio::sync::mpsc::channel(1);
    if desktop {
        // A blocked stdin read must not keep Tokio alive after SIGTERM.
        std::thread::spawn(move || {
            for line in std::io::stdin().lines().map_while(Result::ok) {
                if matches!(line.as_str(), "quit" | "force" | "close")
                    && tx.blocking_send(line).is_err()
                {
                    break;
                }
            }
        });
    }
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut failed = false;
    loop {
        let command = tokio::select! {
            cmd = requests.recv(), if desktop => cmd,
            result = tokio::signal::ctrl_c() => { result?; Some("quit".into()) },
            _ = async {
                #[cfg(unix)]
                terminate.recv().await;
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => Some("quit".into()),
        };
        let force = failed && command.as_deref() == Some("force");
        let guard = state.projects.lock_transition().await;
        if command.as_deref() == Some("close") && state.session_hub.outstanding_count().await > 0 {
            println!("NONOCLAW_BACKGROUND");
            continue;
        }
        match state
            .vm_lifecycle
            .shutdown_locked(state, stop, force, guard)
            .await
        {
            Ok(guard) => return Ok(guard),
            Err(error) => {
                tracing::error!(%error, "VM sync failed, shutdown cancelled");
                if command.is_none() {
                    return Err(error);
                }
                failed = true;
                if desktop {
                    println!("NONOCLAW_SYNC_FAILED");
                } else {
                    eprintln!("VM 文件同步失败，已取消退出。修复后按 Ctrl+C 重试。");
                }
            }
        }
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
        let pending = state.vm_lifecycle.switch(&state, next, false);
        tokio::pin!(pending);
        assert!(futures::poll!(&mut pending).is_pending());
        assert_eq!(state.project().cwd(), cwd);
        drop(guard);
        pending.await.unwrap();
        assert!(changes.has_changed().unwrap());
        assert_eq!(*changes.borrow_and_update(), 2);
        assert_eq!(state.project().cwd(), cwd.join("next"));
    }
}
