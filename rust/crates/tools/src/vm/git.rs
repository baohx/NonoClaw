//! Read-only Git queries for both project information and model context.
use super::{backend, firecracker, ssh, workspace};
use serde::Serialize;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Ready,
    NoRepo,
    Unavailable,
}

#[derive(Debug, Clone, Serialize)]
pub struct Commit {
    pub sha: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub source: &'static str,
    pub state: State,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub staged: u32,
    pub modified: u32,
    pub untracked: u32,
    pub conflicts: u32,
    pub is_empty: bool,
    pub recent_commits: Vec<Commit>,
    pub user: Option<String>,
    #[serde(skip)]
    pub changes: String,
}

impl Snapshot {
    fn empty(source: &'static str, state: State) -> Self {
        Self {
            source,
            state,
            branch: None,
            head: None,
            upstream: None,
            ahead: 0,
            behind: 0,
            staged: 0,
            modified: 0,
            untracked: 0,
            conflicts: 0,
            is_empty: false,
            recent_commits: vec![],
            user: None,
            changes: String::new(),
        }
    }
}

const STATUS: &[&str] = &[
    "status",
    "--porcelain=v2",
    "--branch",
    "--ahead-behind",
    "--untracked-files=normal",
];
const LOG: &[&str] = &[
    "log",
    "-40",
    "--no-show-signature",
    "--no-color",
    "--date=short",
    "--format=%H%x09%an%x09%ad%x09%s",
];
const USER: &[&str] = &["config", "--get", "user.name"];
const OPTIONS: &[&str] = &[
    "--no-pager",
    "--no-optional-locks",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "color.ui=false",
    "-c",
    "core.quotePath=true",
];

fn valid_id(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse(source: &'static str, status: &str, log: &str, user: &str) -> Option<Snapshot> {
    let mut result = Snapshot::empty(source, State::Ready);
    result.user = (!user.trim().is_empty()).then(|| user.trim().into());
    for line in status.lines() {
        if let Some(oid) = line.strip_prefix("# branch.oid ") {
            if oid == "(initial)" {
                result.is_empty = true;
            } else if valid_id(oid) {
                result.head = Some(oid.into());
            } else {
                return None;
            }
        } else if let Some(branch) = line.strip_prefix("# branch.head ") {
            result.branch = Some(
                if branch == "(detached)" {
                    "HEAD (detached)"
                } else {
                    branch
                }
                .into(),
            );
        } else if let Some(upstream) = line.strip_prefix("# branch.upstream ") {
            result.upstream = Some(upstream.into());
        } else if let Some(ab) = line.strip_prefix("# branch.ab +") {
            let (a, b) = ab.split_once(" -")?;
            result.ahead = a.parse().ok()?;
            result.behind = b.parse().ok()?;
        } else if !line.starts_with('#') {
            let (xy, name) = match line.as_bytes().first()? {
                b'1' | b'2' => {
                    let mut fields = line.splitn(if line.starts_with('1') { 9 } else { 10 }, ' ');
                    fields.next()?;
                    let xy = fields.next()?;
                    if xy.len() != 2 {
                        return None;
                    }
                    result.staged += u32::from(!xy.starts_with('.'));
                    result.modified += u32::from(!xy.ends_with('.'));
                    (xy, fields.last()?)
                }
                b'u' => {
                    result.conflicts += 1;
                    ("conflict", line.splitn(11, ' ').last()?)
                }
                b'?' => {
                    result.untracked += 1;
                    ("??", line.strip_prefix("? ")?)
                }
                _ => return None,
            };
            if result.changes.len() < 8192 {
                result.changes.push_str(&format!("{xy} {name}\n"));
            }
        }
    }
    result.branch.as_ref()?;
    if result.head.is_none() != result.is_empty {
        return None;
    }
    for line in log.lines() {
        let mut f = line.splitn(4, '\t');
        let sha = f.next()?;
        if !valid_id(sha) {
            return None;
        }
        result.recent_commits.push(Commit {
            sha: sha.into(),
            author: f.next()?.into(),
            date: f.next()?.into(),
            subject: f.next()?.into(),
        });
    }
    if result.recent_commits.first().map(|c| &c.sha) != result.head.as_ref() {
        return None;
    }
    Some(result)
}

// Read stderr separately from the machine-readable stdout. An incomplete
// snapshot must never turn into a clean status. Only patches may be clipped.
async fn run(mut cmd: Command, patch: bool) -> Option<(i32, String)> {
    let cap = if patch { 24004 } else { 4 * 1024 * 1024 };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    child
        .stdout
        .take()?
        .take(cap + 1)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    if bytes.len() as u64 > cap {
        if !patch {
            return None;
        }
        child.kill().await.ok();
        return Some((0, String::from_utf8_lossy(&bytes).into_owned()));
    }
    let code = child.wait().await.ok()?.code()?;
    Some((code, String::from_utf8_lossy(&bytes).into_owned()))
}

fn local(cwd: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        cmd.env_remove(key);
    }
    cmd.current_dir(cwd)
        .args(OPTIONS)
        .args(args)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

// All remote arguments are fixed below, except a validated hex object ID.
// One SSH connection per snapshot keeps worktree and log reads together.
async fn guest(cwd: &Path, patch: Option<&[&str]>) -> Option<(i32, String)> {
    let _transfer = workspace::TRANSFER.lock().await;
    let _life = backend::VM_LIFECYCLE_LOCK.lock().await;
    let inst = backend::load_instance(cwd, "default")
        .filter(|i| backend::guest_ready_for_project(cwd, i))?;
    let isolated = backend::settings_for(cwd).workspace_mode.as_deref() == Some("isolated");
    let root = if isolated {
        workspace::workspace_root(cwd)
    } else {
        firecracker::WORKSPACE_MOUNT.to_owned()
    };
    let mut script = format!("set -e; export LC_ALL=C GIT_TERMINAL_PROMPT=0; cd '{root}'; test \"$(pwd -P)\" = '{root}'; ");
    if !isolated {
        script.push_str("mountpoint -q .; ");
    }
    script.push_str("command -v git >/dev/null; if ! test -e .git; then exit 44; fi; ");
    let git = format!("git {}", OPTIONS.join(" "));
    if let Some(args) = patch {
        script.push_str(&format!("exec {git} {}", args.join(" ")));
    } else {
        script.push_str(&format!(
            r#"
{git} {}
printf '\000'
if {git} rev-parse --verify --quiet HEAD >/dev/null; then {git} {}; fi
printf '\000'
{git} {} || test $? = 1
"#,
            STATUS.join(" "),
            LOG.join(" "),
            USER.join(" ")
        ));
    }
    let mut cmd = Command::new("ssh");
    cmd.args(ssh::base_ssh_args(cwd, &inst)).arg(script);
    run(cmd, patch.is_some()).await
}

async fn read(cwd: &Path, source: &'static str) -> Option<Snapshot> {
    if source == "vm" {
        let (code, raw) = guest(cwd, None).await?;
        if code == 44 {
            return Some(Snapshot::empty(source, State::NoRepo));
        }
        if code != 0 {
            return None;
        }
        let mut data = raw.split('\0');
        return parse(source, data.next()?, data.next()?, data.next()?);
    }
    if source != "host" {
        return None;
    }
    let (code, status) = run(local(cwd, STATUS), false).await?;
    if code != 0 {
        return (code == 128 && !cwd.ancestors().any(|p| p.join(".git").exists()))
            .then(|| Snapshot::empty(source, State::NoRepo));
    }
    let (log, user) = tokio::join!(run(local(cwd, LOG), false), run(local(cwd, USER), false));
    let (log_code, log) = log?;
    let (user_code, user) = user?;
    if (log_code != 0 && !status.starts_with("# branch.oid (initial)\n"))
        || !matches!(user_code, 0 | 1)
    {
        return None;
    }
    parse(source, &status, &log, &user)
}

pub async fn snapshot(cwd: &Path) -> Snapshot {
    let source = if backend::vm_mode_for(cwd) {
        "vm"
    } else {
        "host"
    };
    timeout(Duration::from_secs(12), read(cwd, source))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| Snapshot::empty(source, State::Unavailable))
}

pub async fn show(cwd: &Path, sha: &str) -> Option<String> {
    if !(4..=64).contains(&sha.len()) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let commit = format!("{sha}^{{commit}}");
    let args = [
        "show",
        "--no-ext-diff",
        "--no-textconv",
        "--no-show-signature",
        "--stat",
        "--patch",
        "--no-color",
        &commit,
        "--",
    ];
    let (code, output) = timeout(Duration::from_secs(12), async {
        if backend::vm_mode_for(cwd) {
            guest(cwd, Some(&args)).await
        } else {
            run(local(cwd, &args), true).await
        }
    })
    .await
    .ok()??;
    if code != 0 || output.is_empty() {
        return None;
    }
    let mut text: String = output.chars().take(6000).collect();
    if text.len() < output.len() {
        text.push('…')
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mixed_changes_and_rejects_inconsistent_snapshots() {
        let id = "a".repeat(40);
        let status = format!("# branch.oid {id}\n# branch.head dev\n# branch.upstream origin/dev\n# branch.ab +2 -3\n1 MM N... 1 1 1 a b file name\n2 R. N... 1 1 1 a b R100 new\told\nu UU N... 1 1 1 1 a b c unresolved\n? other\n");
        let log = format!("{id}\tDev\t2026-01-01\tFix issue");
        let git = parse("vm", &status, &log, "").unwrap();
        assert_eq!((git.ahead, git.behind), (2, 3));
        assert_eq!(
            (git.staged, git.modified, git.conflicts, git.untracked),
            (2, 1, 1, 1)
        );
        assert_eq!(
            git.changes,
            "MM file name\nR. new\told\nconflict unresolved\n?? other\n"
        );
        assert!(parse("vm", &status, "", "").is_none());
        assert!(parse("vm", &status, &log.replace(&id, &"b".repeat(40)), "").is_none());
        assert!(parse("vm", "", "", "").is_none());
    }

    #[tokio::test]
    async fn host_repo_does_not_supply_a_missing_guest() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        for args in [
            &["init", "-q", "-b", "host-only"][..],
            &[
                "-c",
                "user.name=Dev",
                "-c",
                "user.email=dev@example.invalid",
                "commit",
                "-qm",
                "host commit",
                "--allow-empty",
            ],
        ] {
            assert_eq!(run(local(cwd, args), false).await.unwrap().0, 0);
            let host = read(cwd, "host").await.unwrap();
            assert_eq!(host.branch.as_deref(), Some("host-only"));
            assert_eq!(host.is_empty, args[0] == "init");
            assert!(read(cwd, "vm").await.is_none());
            if let Some(id) = host.head {
                assert!(guest(cwd, Some(&["show", &id])).await.is_none());
            }
        }
        for invalid in ["123", "--help", "abcde;ls", "1234\n"] {
            assert!(show(cwd, invalid).await.is_none());
        }
    }
}
