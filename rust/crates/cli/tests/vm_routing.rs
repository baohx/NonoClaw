//! Exercise production routing. The tools crate disables VM routing under cfg(test).
#[cfg(unix)]
#[test]
fn unavailable_guest_never_runs_shell_or_writes_on_host() {
    use serde_json::{json, Value};
    use std::io::Write;
    use std::process::{Command, Stdio};

    let root = tempfile::tempdir().unwrap();
    // macOS temp paths can start with /var while current_dir() returns
    // /private/var. Use the child process's physical path for file arguments.
    let physical_root = root.path().canonicalize().unwrap();
    let home = physical_root.join(".nonoclaw");
    let project = physical_root.join("project");
    let native = home.join("native-workspaces/app");
    let storage = home.join("native-vms/app");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&native).unwrap();
    std::fs::write(native.join("source.rs"), "fn host_only_symbol() {}").unwrap();
    std::fs::create_dir_all(&storage).unwrap();
    std::fs::write(
        storage.join("workspace.json"),
        r#"{"state":"initializing","source":"","branch":""}"#,
    )
    .unwrap();
    let project_settings = project.join(".nonoclaw/settings.json");
    std::fs::create_dir_all(project_settings.parent().unwrap()).unwrap();
    std::fs::write(&project_settings, r#"{"vm":{"defaultExecution":"host"}}"#).unwrap();
    for (project, global, explicit, mode) in [
        (&project, "vm", None, "vm"),
        (&project, "host", Some("vm"), "vm"),
        (&project, "vm", Some("host"), "host"),
        (&project, "host", None, "host"),
        (&native, "host", None, "vm"),
        (&native, "vm", Some("host"), "vm"),
    ] {
        let settings =
            json!({"vm":{"defaultExecution":global, "backend":"qemu","workspaceMode":"isolated"}});
        std::fs::write(home.join("settings.json"), settings.to_string()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_nonoclaw"));
        if let Some(policy) = explicit {
            let file = physical_root.join("override.json");
            std::fs::write(&file, json!({"vm":{"defaultExecution":policy}}).to_string()).unwrap();
            command.arg("--settings").arg(file);
        }
        let mut child = command
            .arg("--mcp-serve")
            .current_dir(project)
            .env("HOME", &physical_root)
            .env("NONOCLAW_HOME", &home)
            .env("NONOCLAW_VM_DIR", physical_root.join("missing"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut calls = vec![
            ("Bash", json!({"command":"touch shell-marker"})),
            (
                "Write",
                json!({"file_path":project.join("write-marker"),"content":"test"}),
            ),
        ];
        if project == &native {
            for operation in [
                "documentSymbol",
                "workspaceSymbol",
                "goToDefinition",
                "findReferences",
            ] {
                calls.push((
                    "LSP",
                    json!({
                        "operation":operation, "filePath":"source.rs", "line":1,
                        "character":4, "query":"host_only_symbol"
                    }),
                ));
            }
        }
        for (id, (name, args)) in calls.iter().enumerate() {
            let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}});
            writeln!(stdin, "{request}").unwrap();
        }
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let replies = String::from_utf8(output.stdout).unwrap();
        assert_eq!(replies.lines().count(), calls.len());
        for line in replies.lines() {
            let reply: Value = serde_json::from_str(line).unwrap();
            assert_eq!(reply["result"]["isError"], mode == "vm", "{line}");
            if mode == "vm" {
                assert!(line.contains("未找到 VM 基础镜像"), "{line}");
            }
        }
        for marker in ["shell-marker", "write-marker"] {
            assert_eq!(project.join(marker).exists(), mode == "host");
            if mode == "host" {
                std::fs::remove_file(project.join(marker)).unwrap();
            }
        }
    }
}
