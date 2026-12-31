use std::fs;
use std::path::Path;

const BEGIN: &str = "<!-- nonoclaw:vm-usage -->";
const END: &str = "<!-- /nonoclaw:vm-usage -->";

const BODY: &str = "\
## MicroVM

In VM mode the desktop/web backend starts the selected project's default guest automatically. Switching projects in the web UI stops the previous project's guest. Normal backend exit stops the guest and preserves its disk. Explicit project modes take precedence over the global vm.defaultExecution default for legacy projects. Local projects execute on the host.

Prefer VmBrowser for websites, VmDesktop for graphical applications, Bash or VmExec for commands and the file tools for project files. Never retry failures on the host. Package installation, Docker and remote Git commands also run in the guest and may lack credentials or services. Isolated guests can read the bound GitHub repository. Check `git config --get nonoclaw.githubAuth` in the guest. In `app` mode PRs are read-only and pushes are limited to the branch from `git config --get nonoclaw.pushBranch`. Without that branch, App access is read-only even in the Git panel. In `gh` mode use the Git panel to confirm pushes and PR changes. Never request or copy host credentials.

VM-native projects keep all source files and Git history on the persistent default VM disk. Never align, mirror, or import from the host. Prefer relative paths under the guest worktree.

With Firecracker shared mode the selected directory is mounted in the guest at `/workspace`. On macOS, QEMU does not mount the project. Use isolated mode for QEMU. In hybrid mode file and command tools synchronize a filtered copy under `/workspace/<project>`. Desktop saves sync automatically for the active default guest. Before tools run, sync applies the host version on conflicts after backing up divergent guest data. Guest-only changes still sync back. No manual merge is required. Git metadata and credential files are excluded. Prefer relative paths.
";

pub fn vm_usage_section() -> String {
    format!("{BEGIN}\n{BODY}{END}\n")
}

/// Keep user-authored notes while replacing the managed cross-mode instructions
/// only in the native model context. Never rewrite the global file here.
pub fn native_notes(text: &str) -> String {
    if !text
        .split_once(BEGIN)
        .is_some_and(|(_, rest)| rest.contains(END))
    {
        return text.to_owned();
    }
    upsert_section(text, "Use Git in the project VM. Respect repository permissions. Confirm pushes and PR changes through the Git panel. Never request or copy credentials.\n")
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
    fn native_notes_preserve_user_text_and_drop_mixed_mode_advice() {
        let original = format!("before\n{}after", vm_usage_section());
        let native = native_notes(&original);
        assert!(native.starts_with("before") && native.ends_with("after"));
        assert!(!native.contains("VmExec") && !native.contains("hybrid mode"));
        assert_eq!(native_notes("user notes"), "user notes");
    }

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
