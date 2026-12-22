//! Opt-in smoke test. Requires a disposable, already initialized native VM copy.
use nonoclaw_core::PermissionMode;
use nonoclaw_tools::{register_all, tool::ToolCtx, vm, LocalEnvironment, ToolOptions};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

#[tokio::test]
#[ignore = "requires NONOCLAW_HOME pointing at a disposable QEMU copy and NONOCLAW_NATIVE_TEST_PROJECT"]
async fn native_guest() -> anyhow::Result<()> {
    let name = std::env::var("NONOCLAW_NATIVE_TEST_PROJECT")?;
    let data = std::path::PathBuf::from(std::env::var_os("NONOCLAW_HOME").unwrap());
    let cwd = data.join("native-workspaces").join(&name);
    anyhow::ensure!(vm::project::is_native(&cwd) && cwd.is_dir());
    let cancel = CancellationToken::new();
    let options = ToolOptions {
        video_models: Default::default(),
        model: "test".into(),
        permission_mode: PermissionMode::Default,
        is_non_interactive: true,
        max_budget_usd: None,
    };
    let ctx = ToolCtx {
        cwd: &cwd,
        options: &options,
        cancel: &cancel,
        tool_use_id: "test",
        task_scope: None,
        subagent: None,
        graph_runner: None,
        question: None,
        background_registry: None,
        environment: &LocalEnvironment,
        session_reader: None,
    };
    let (registry, _) = register_all();
    let native = registry.native_workspace();
    let run = |name: &str, input: Value| {
        let tool = native.find(name).unwrap();
        let ctx = &ctx;
        async move { tool.call(input, ctx, CancellationToken::new()).await }
    };
    let result: anyhow::Result<()> = async {
        let root = vm::workspace::workspace_root(&cwd);
        let result = run(
            "Bash",
            json!({"command":"pwd && git rev-parse --show-toplevel"}),
        )
        .await?;
        println!("{}", result.data);
        anyhow::ensure!(result.ran_in_vm && result.data.matches(&root).count() == 2);
        let read = run("Read", json!({"file_path":"frontend/index.html","limit":2})).await?;
        anyhow::ensure!(read.ran_in_vm && read.data.contains("html"), "read failed");
        println!("Read OK");
        let rules = vm::workspace::native_instructions(&cwd, 2048, &cancel).await?;
        println!("Guest rules loaded: {}", rules.len());
        let stale = run(
            "Bash",
            json!({"command":format!("cd '{}' && pwd",cwd.display())}),
        )
        .await?;
        anyhow::ensure!(stale.ran_in_vm && stale.data.trim() == format!("[vm] {root}"));
        anyhow::ensure!(run("Read", json!({"file_path":"/etc/passwd"}))
            .await
            .is_err());
        anyhow::ensure!(run("VmBrowser", json!({"vm":"other","type":"snapshot"}))
            .await
            .is_err());
        println!("Legacy alias and rejected out-of-project operations OK");
        let mut shot = None;
        for _ in 0..12 {
            let frame = run("VmBrowser", json!({"type":"screenshot"})).await?;
            if frame.ran_in_vm {
                shot = Some(frame);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        let shot = shot.ok_or_else(|| anyhow::anyhow!("no browser screenshot"))?;
        println!("{}", shot.data);
        let path = shot.data.split_whitespace().nth(2).unwrap();
        anyhow::ensure!(
            path.starts_with("/tmp/nonoclaw-shot-") && !std::path::Path::new(path).exists()
        );
        let result = run(
            "Bash",
            json!({"command":format!("od -An -tx1 -N8 {path} && unlink {path}")}),
        )
        .await?;
        anyhow::ensure!(
            result.ran_in_vm && result.data.contains("89 50 4e 47 0d 0a 1a 0a"),
            "{}",
            result.data
        );
        println!("PNG read via Bash OK");
        Ok(())
    }
    .await;
    vm::release_project_vms(&cwd, false).await?;
    result
}
