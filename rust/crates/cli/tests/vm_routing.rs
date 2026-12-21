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
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    for mode in ["vm", "host"] {
        let settings =
            json!({"vm":{"defaultExecution":mode, "backend":"qemu","workspaceMode":"isolated"}});
        std::fs::write(home.join("settings.json"), settings.to_string()).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_nonoclaw"))
            .arg("--mcp-serve")
            .current_dir(&project)
            .env("HOME", &physical_root)
            .env("NONOCLAW_HOME", &home)
            .env("NONOCLAW_VM_DIR", physical_root.join("missing"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        for (id, (name, args)) in [
            ("Bash", json!({"command":"touch shell-marker"})),
            (
                "Write",
                json!({"file_path":project.join("write-marker"),"content":"test"}),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}});
            writeln!(stdin, "{request}").unwrap();
        }
        drop(stdin);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let replies = String::from_utf8(output.stdout).unwrap();
        assert_eq!(replies.lines().count(), 2);
        for line in replies.lines() {
            let reply: Value = serde_json::from_str(line).unwrap();
            assert_eq!(reply["result"]["isError"], mode == "vm", "{line}");
            if mode == "vm" {
                assert!(line.contains("copy rootfs"), "{line}");
            }
        }
        for marker in ["shell-marker", "write-marker"] {
            assert_eq!(project.join(marker).exists(), mode == "host");
        }
    }
}
