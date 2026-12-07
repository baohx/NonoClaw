use std::fs;
use std::path::Path;

const BEGIN: &str = "<!-- nonoclaw:vm-usage -->";
const END: &str = "<!-- /nonoclaw:vm-usage -->";

const BODY: &str = "\
## MicroVM

`vm.defaultExecution` in `~/.nonoclaw/settings.json` selects where shell work runs. `vm` is the default and uses the microVM. `host` runs commands on the host.

On Linux with Firecracker, the selected project directory is exported over NFS and mounted in the guest at `/workspace`. The files are the same ones as on the host. `VmExec`, and `Bash` when it is routed into the guest, start in `/workspace`. The export is chosen when that guest boots. Switching projects in the web UI stops the previous project's guest. When `vm.defaultExecution` is `vm`, NonoClaw then starts this project's guest, so `/workspace` is the project you just selected. A guest booted for another directory is not used for the new project.

Prepare the guest with the `Vm` tool, action `ensure` (the instance name is `default` when omitted). Run a command with `VmExec` and a `command` string. Packages installed with apt stay on that project's VM disk across stop and start.

`VmFs` `put` and `get` move files that live outside the project. Files inside the project are already at `/workspace`.

`docker`, `systemctl`, `sudo`, host `apt`, and git commands that talk to a remote (`fetch`, `pull`, `push`, `clone`) stay on the host. The guest does not have the host credentials or the Docker socket.

On macOS, QEMU does not mount the project at `/workspace`. `Bash` stays on the host when that mount is missing. `VmExec` still runs inside the guest, and `cd /workspace` does nothing until the directory is mounted. Use `VmFs` to copy project files into or out of the guest.
";

pub fn vm_usage_section() -> String {
    format!("{BEGIN}\n{BODY}{END}\n")
}

/// Insert or replace the managed VM section in `data_dir/NONOCLAW.md`.
/// Other text in the file is left in place. A second call with the same
/// section does not rewrite the file.
pub fn ensure_user_vm_usage(data_dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let path = data_dir.join("NONOCLAW.md");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let next = upsert_section(&existing, &vm_usage_section());
    if next == existing {
        return Ok(());
    }
    let tmp = data_dir.join(".NONOCLAW.md.tmp");
    fs::write(&tmp, &next)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

fn upsert_section(existing: &str, section: &str) -> String {
    if let Some(start) = existing.find(BEGIN) {
        let end = existing[start..]
            .find(END)
            .map(|rel| {
                let mut end = start + rel + END.len();
                if existing.as_bytes().get(end) == Some(&b'\n') {
                    end += 1;
                }
                end
            })
            .unwrap_or(existing.len());
        return format!("{}{}{}", &existing[..start], section, &existing[end..]);
    }
    let mut next = existing.to_string();
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    if !next.is_empty() {
        next.push('\n');
    }
    next.push_str(section);
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_writes_vm_usage_and_keeps_user_notes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("NONOCLAW.md"),
            "# Notes\n\nPrefer small diffs.\n",
        )
        .unwrap();
        ensure_user_vm_usage(dir.path()).unwrap();
        let text = fs::read_to_string(dir.path().join("NONOCLAW.md")).unwrap();
        assert!(text.starts_with("# Notes\n\nPrefer small diffs.\n\n"));
        assert!(text.contains("mounted in the guest at `/workspace`"));
        assert!(
            text.contains("Switching projects in the web UI stops the previous project's guest")
        );
        assert!(text.contains("On macOS, QEMU does not mount the project"));
        let stamped = fs::metadata(dir.path().join("NONOCLAW.md"))
            .unwrap()
            .modified()
            .unwrap();
        ensure_user_vm_usage(dir.path()).unwrap();
        let again = fs::read_to_string(dir.path().join("NONOCLAW.md")).unwrap();
        assert_eq!(again, text);
        assert_eq!(
            fs::metadata(dir.path().join("NONOCLAW.md"))
                .unwrap()
                .modified()
                .unwrap(),
            stamped
        );
    }

    #[test]
    fn ensure_replaces_a_stale_vm_section() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("NONOCLAW.md"),
            format!("# Keep\n\n{BEGIN}\nold vm notes\n{END}\n\n# After\n"),
        )
        .unwrap();
        ensure_user_vm_usage(dir.path()).unwrap();
        let text = fs::read_to_string(dir.path().join("NONOCLAW.md")).unwrap();
        assert!(text.starts_with("# Keep\n\n"));
        assert!(text.contains("# After\n"));
        assert!(!text.contains("old vm notes"));
        assert_eq!(text.matches(BEGIN).count(), 1);
    }

    #[test]
    fn ensure_creates_the_file_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        ensure_user_vm_usage(dir.path()).unwrap();
        let text = fs::read_to_string(dir.path().join("NONOCLAW.md")).unwrap();
        assert!(text.starts_with(BEGIN));
        assert!(text.contains("/workspace"));
    }
}
