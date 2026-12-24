//! Three-way reconciliation for an isolated project. The baseline records only
//! versions actually shared by the two sides, never an unverified rescan.
use super::{backend, ssh, sync_host as host, workspace, VmInstance};
use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdout, Command},
};

type Files = BTreeMap<String, String>;
// Before-content hash, original and target Git file modes. Persist before
// allowing Git to touch the worktree, including across backend restarts.
pub(super) type Checkout = BTreeMap<String, (Option<String>, String, String)>;

#[derive(Serialize, Deserialize, Default, PartialEq)]
struct State {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    checkout: Checkout,
    #[serde(default)]
    executable: Option<BTreeSet<String>>,
    base: Files,
    conflicts: BTreeMap<String, String>,
    pending: BTreeMap<String, Pair>,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Pair {
    host: Option<String>,
    guest: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Change {
    Equal,
    Upload,
    Download,
    Conflict,
}

fn change<T: PartialEq>(base: Option<T>, h: Option<T>, g: Option<T>, conflict: bool) -> Change {
    if h == g {
        Change::Equal
    } else if conflict {
        Change::Conflict
    } else if h == base {
        Change::Download
    } else if g == base {
        Change::Upload
    } else {
        Change::Conflict
    }
}

#[derive(Deserialize)]
struct Scan {
    fresh: bool,
    executable: BTreeSet<String>,
    files: Files,
    blocked: Vec<String>,
}

struct Bridge {
    child: Child,
    reader: BufReader<ChildStdout>,
    root: String,
}

impl Bridge {
    fn open(cwd: &Path, inst: &VmInstance) -> Result<Self> {
        let script = include_str!("sync_guest.py").replace('\'', "'\\''");
        let mut child = Command::new("ssh")
            .args(ssh::base_ssh_args(cwd, inst))
            .arg(format!("python3 -I -c '{script}'"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let reader = BufReader::new(child.stdout.take().unwrap());
        Ok(Self {
            child,
            reader,
            root: workspace::workspace_root(cwd),
        })
    }

    async fn call(&mut self, mut req: Value) -> Result<Value> {
        req["root"] = json!(self.root);
        req["exclude"] = json!(workspace::SYNC_EXCLUDED_DIRS);
        let mut bytes = serde_json::to_vec(&req)?;
        bytes.push(b'\n');
        let stream = self.child.stdin.as_mut().unwrap();
        stream.write_all(&bytes).await?;
        let mut line = String::new();
        if self.reader.read_line(&mut line).await? == 0 {
            use tokio::io::AsyncReadExt;
            let mut err = String::new();
            self.child
                .stderr
                .take()
                .unwrap()
                .take(4096)
                .read_to_string(&mut err)
                .await?;
            bail!("VM sync bridge ended: {}", err.trim());
        }
        Ok(serde_json::from_str(&line)?)
    }

    async fn get(&mut self, path: &str, expected: &str) -> Result<(Vec<u8>, u32)> {
        let r = self
            .call(json!({"op":"get","path":path,"expected":expected}))
            .await?;
        let data = STANDARD.decode(r["data"].as_str().context("missing VM data")?)?;
        ensure!(
            format!("{:x}", Sha256::digest(&data)) == expected,
            "VM changed during download: {path}"
        );
        Ok((data, serde_json::from_value(r["mode"].clone())?))
    }

    async fn upload(&mut self, items: &mut Vec<Value>) -> Result<()> {
        if !items.is_empty() {
            let r = self
                .call(json!({"op":"batch","items":std::mem::take(items)}))
                .await?;
            ensure!(r == json!({}), "VM rejected upload");
        }
        Ok(())
    }
}

fn save(path: &Path, state: &State) -> Result<()> {
    let temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    serde_json::to_writer(temp.as_file(), state)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

fn set_mode(modes: &mut BTreeSet<String>, path: &str, enabled: bool) {
    if enabled {
        modes.insert(path.to_owned());
    } else {
        modes.remove(path);
    }
}

fn set(files: &mut Files, path: &str, value: Option<&String>) {
    if let Some(hash) = value {
        files.insert(path.to_owned(), hash.clone());
    } else {
        files.remove(path);
    }
}

fn backup_valid(dir: &Path, path: &str, versions: &Pair) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    if !meta.is_dir() {
        return false;
    }
    let Ok(info) = fs::read(dir.join("info.json")) else {
        return false;
    };
    let Ok(info) = serde_json::from_slice::<Value>(&info) else {
        return false;
    };
    info["path"] == path
        && info["versions"] == json!(versions)
        && [("host", &versions.host), ("guest", &versions.guest)]
            .into_iter()
            .all(|(name, version)| match version {
                Some(hash) => host::get(dir, name, hash).is_ok(),
                None => fs::symlink_metadata(dir.join(name))
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            })
}

async fn backup(
    dir: &Path,
    path: &str,
    base: Option<&String>,
    pair: &Pair,
    host_bytes: Option<&[u8]>,
    bridge: &mut Bridge,
) -> Result<()> {
    let id = format!("{:x}", Sha256::digest(serde_json::to_vec(&(path, pair))?));
    let recovery = dir.join("conflicts");
    fs::create_dir_all(&recovery)?;
    let mut dest = recovery.join(&id);
    if dest.try_exists()? {
        if backup_valid(&dest, path, pair) {
            return Ok(());
        }
        // Keep damaged or manually edited recovery files intact.
        dest = recovery.join(format!("{id}-{}", uuid::Uuid::new_v4()));
    }
    let temp = tempfile::tempdir_in(&recovery)?;
    if let Some(bytes) = host_bytes {
        fs::write(temp.path().join("host"), bytes)?;
    }
    if let Some(hash) = &pair.guest {
        fs::write(temp.path().join("guest"), bridge.get(path, hash).await?.0)?;
    }
    fs::write(
        temp.path().join("info.json"),
        serde_json::to_vec_pretty(&json!({"path":path,"base":base,"versions":pair}))?,
    )?;
    fs::rename(temp.path(), &dest)?;
    tracing::info!(%path, recovery=%dest.display(), "VM conflict backed up before applying host version");
    Ok(())
}

pub(super) async fn lock_files(
    cwd: &Path,
    inst: &VmInstance,
    background: bool,
) -> Result<Option<fs::File>> {
    let dir = backend::instance_dir(cwd, &inst.name);
    let lock = fs::File::create(dir.join("sync.lock"))?;
    #[cfg(unix)]
    // A second backend or MCP client may be finishing a background pass.
    // Foreground tools wait within the overall sync deadline.
    loop {
        match rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => break,
            Err(rustix::io::Errno::WOULDBLOCK) if background => return Ok(None),
            Err(rustix::io::Errno::WOULDBLOCK) => {
                tokio::time::sleep(Duration::from_millis(100)).await
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Some(lock))
}

pub(super) fn begin_checkout(cwd: &Path, inst: &VmInstance, checkout: Checkout) -> Result<()> {
    let manifest = backend::instance_dir(cwd, &inst.name).join("sync-v2.json");
    let mut state: State = serde_json::from_slice(&fs::read(&manifest)?)?;
    ensure!(state.checkout.is_empty(), "前一次分支操作仍在同步");
    for (path, (hash, before, after)) in &checkout {
        ensure!(
            state.base.get(path) == hash.as_ref(),
            "同步基线已变化，请刷新"
        );
        if hash.is_some() {
            ensure!(
                host::executable(cwd, path)? == (before == "100755"),
                "宿主执行权限不一致，请先核对 {path}"
            );
        }
        ensure!(
            matches!(after.as_str(), "000000" | "100644" | "100755"),
            "不支持的文件模式"
        );
    }
    state.checkout = checkout;
    save(&manifest, &state)
}

// Return true if files were transferred so foreground callers can rescan.
async fn pass(cwd: &Path, inst: &VmInstance, background: bool) -> Result<bool> {
    ensure!(
        backend::guest_ready_for_project(cwd, inst),
        "VM is not bound to this project"
    );
    let dir = backend::instance_dir(cwd, &inst.name);
    let Some(_lock) = lock_files(cwd, inst, background).await? else {
        return Ok(false);
    };
    let manifest = dir.join("sync-v2.json");
    let (mut state, init) = match fs::read(&manifest) {
        Ok(bytes) => (serde_json::from_slice::<State>(&bytes)?, false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (State::default(), true),
        Err(e) => return Err(e.into()),
    };
    let root = cwd.to_owned();
    let host::Scan {
        files: local,
        mut blocked,
        executable: host_modes,
    } = tokio::task::spawn_blocking(move || host::scan(&root)).await??;
    let mut bridge = Bridge::open(cwd, inst)?;
    let remote: Scan =
        serde_json::from_value(bridge.call(json!({"op":"scan","init":init})).await?)?;
    // Legacy manifests were written before upload; never infer a deletion from
    // an incomplete old tree. An existing untracked guest file may be stale.
    let adopting = init && !remote.fresh;
    let recovering = !state.checkout.is_empty();
    let legacy_modes = state.executable.is_none();
    let modes = state.executable.get_or_insert_with(BTreeSet::new);
    blocked.extend(remote.blocked);
    let blocked: BTreeSet<_> = blocked.into_iter().collect();
    let paths: BTreeSet<_> = local
        .keys()
        .chain(remote.files.keys())
        .chain(state.base.keys())
        .chain(state.checkout.keys())
        .chain(state.conflicts.keys())
        // A stale manifest may still contain directories excluded by a newer
        // client. Never let those paths reach the guest bridge.
        .filter(|path| workspace::is_sync_path_allowed(path))
        .cloned()
        .collect();
    let mut pending = BTreeMap::new();
    let mut uploads = Vec::new();
    let mut size = 0;
    let mut dirty = init || recovering || legacy_modes;
    let mut transferred = false;
    for path in paths {
        let checkout = state.checkout.get(&path);
        if !workspace::is_sync_path_allowed(&path)
            || crate::sensitive::is_sensitive_path(&cwd.join(&path))
            || Path::new(&path)
                .ancestors()
                .any(|p| blocked.contains(p.to_str().unwrap_or_default()))
        {
            ensure!(checkout.is_none(), "分支文件无法安全同步 {path}");
            continue;
        }
        let h = local.get(&path);
        let g = remote.files.get(&path);
        let base = state.base.get(&path);
        let guest_x = cfg!(unix) && remote.executable.contains(&path);
        let host_x = host_modes.contains(&path);
        let base_x = modes.contains(&path);
        if let Some((old, before, _)) = checkout {
            let same = h == g && guest_x == host_x;
            if !same && (h != old.as_ref() || host_x != (before == "100755")) {
                let pair = Pair {
                    host: h.cloned(),
                    guest: g.cloned(),
                };
                let bytes = h
                    .map(|hash| host::get(cwd, &path, hash).map(|v| v.0))
                    .transpose()?;
                backup(&dir, &path, base, &pair, bytes.as_deref(), &mut bridge).await?;
                bail!("分支切换期间宿主文件发生变化，已保存双份备份。请核对 {path} 并使两端一致后重试");
            }
            if !same {
                let (data, mode) = if let Some(hash) = g {
                    let (bytes, mode) = bridge.get(&path, hash).await?;
                    (Some(bytes), mode)
                } else {
                    (None, 0)
                };
                host::apply(cwd, &path, h.map(String::as_str), data.as_deref(), mode)?;
                transferred = true;
            }
            set_mode(modes, &path, guest_x);
            set(&mut state.base, &path, g);
            state.conflicts.remove(&path);
            continue;
        }
        let action = change(
            base.map(|hash| (hash, base_x)),
            h.map(|hash| (hash, host_x)),
            g.map(|hash| (hash, guest_x)),
            state.conflicts.contains_key(&path)
                || (adopting && g.is_some())
                || (legacy_modes && h == g && host_x != guest_x),
        );
        if action == Change::Equal {
            dirty |= state.conflicts.remove(&path).is_some() || h != base || base_x != host_x;
            set_mode(modes, &path, host_x);
            if h != base {
                set(&mut state.base, &path, h);
            }
            continue;
        }
        let pair = Pair {
            host: h.cloned(),
            guest: g.cloned(),
        };
        if background && !init && state.pending.get(&path) != Some(&pair) {
            pending.insert(path, pair);
            continue;
        }
        match action {
            Change::Equal => unreachable!(),
            Change::Conflict | Change::Upload => {
                let (data, mode) = if let Some(hash) = h {
                    let (bytes, mode) = host::get(cwd, &path, hash)?;
                    size += bytes.len();
                    (Some(bytes), mode)
                } else {
                    (None, 0)
                };
                if action == Change::Conflict {
                    backup(&dir, &path, base, &pair, data.as_deref(), &mut bridge).await?;
                    // The updated state is published only after all conditional uploads succeed.
                    state.conflicts.remove(&path);
                }
                let data = data.map(|bytes| STANDARD.encode(bytes));
                uploads
                    .push(json!({"op":"apply","path":path,"expected":g,"data":data,"mode":mode}));
                if size >= 1024 * 1024 || uploads.len() >= 128 {
                    bridge.upload(&mut uploads).await?;
                    size = 0;
                }
                set_mode(modes, &path, host_x);
                set(&mut state.base, &path, h);
            }
            Change::Download => {
                let (data, mode) = if let Some(hash) = g {
                    let (bytes, mode) = bridge.get(&path, hash).await?;
                    (Some(bytes), mode)
                } else {
                    (None, 0)
                };
                host::apply(cwd, &path, h.map(String::as_str), data.as_deref(), mode)?;
                set_mode(modes, &path, guest_x);
                set(&mut state.base, &path, g);
            }
        }
        transferred = true;
        dirty = true;
    }
    bridge.upload(&mut uploads).await?;
    state.checkout.clear();
    if dirty || state.pending != pending {
        state.pending = pending;
        save(&manifest, &state)?;
    }
    Ok(transferred)
}

async fn timed(cwd: &Path, inst: &VmInstance, background: bool) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(120), async {
        // Reconcile changes made while a batch was in flight before handing
        // the workspace to a tool. A busy editor must not cause an endless loop.
        for _ in 0..3 {
            if !pass(cwd, inst, background).await? || background {
                return Ok(());
            }
        }
        bail!("Workspace still changing after sync, retry the operation")
    })
    .await
    .map_err(|_| anyhow!("VM sync timed out"))?
}

pub(super) async fn reconcile(cwd: &Path, inst: &VmInstance) -> nonoclaw_core::Result<()> {
    if backend::is_native(cwd) {
        return Ok(());
    }
    timed(cwd, inst, false)
        .await
        .map_err(|e| nonoclaw_core::Error::Tool {
            tool: "VmWorkspace".into(),
            message: format!("{e:#}"),
        })
}

// The offline copy may take minutes. An editor outside NonoClaw can still
// change the host during that window. Compare against the final shared
// baseline, including deletions and permission changes, before publication.
pub(super) fn verify_migration(cwd: &Path, dir: &Path) -> Result<()> {
    let state: State = serde_json::from_slice(&fs::read(dir.join("sync-v2.json"))?)?;
    ensure!(
        !dir.join("sync-pending").try_exists()?
            && state.checkout.is_empty()
            && state.pending.is_empty()
            && state.conflicts.is_empty(),
        "项目仍有待同步的改动，请完成同步后重试"
    );
    let local = host::scan(cwd)?;
    let modes = state.executable.context("请先完成一次文件同步")?;
    let included = |path: &str| {
        !path
            .split('/')
            .any(|part| workspace::is_sync_excluded(part.as_ref()))
            && !crate::sensitive::is_sensitive_path(&cwd.join(path))
    };
    if let Some(path) = local.blocked.iter().find(|p| included(p)) {
        bail!("宿主机存在无法安全同步的文件 {path}，请核对后重试");
    }
    for path in state.base.keys().chain(local.files.keys()) {
        if included(path) {
            ensure!(
                local.files.get(path) == state.base.get(path)
                    && local.executable.contains(path) == modes.contains(path),
                "迁移期间文件发生变化或尚未同步 {path}，请重试"
            );
        }
    }
    Ok(())
}

// Callers hold TRANSFER then VM_LIFECYCLE_LOCK until the guest stops.
pub(super) async fn flush(cwd: &Path, inst: &VmInstance, force: bool) -> Result<()> {
    if backend::is_native(cwd) {
        if !force && backend::guest_running_for_project(cwd, inst) {
            ensure!(
                matches!(ssh::exec(cwd, inst, "sync", 15).await, Ok((0, _))),
                "无法确认原生工作区已写入 VM 磁盘"
            );
        }
        return Ok(());
    }
    let dir = backend::instance_dir(cwd, &inst.name);
    let pending = dir.join("sync-pending");
    if !pending.try_exists()?
        && (backend::settings_for(cwd).workspace_mode.as_deref() != Some("isolated")
            || (inst.name != "default" && !dir.join("sync-v2.json").try_exists()?))
    {
        return Ok(());
    }
    if let Err(error) = fs::File::create(&pending).and_then(|f| f.sync_all()) {
        if !force {
            return Err(error.into());
        }
        tracing::error!(%error, "cannot persist pending VM sync");
    }
    if force {
        return Ok(());
    }
    ensure!(
        backend::guest_ready_for_project(cwd, inst),
        "VM unavailable for final sync"
    );
    tokio::time::timeout(Duration::from_secs(120), async {
        for delay in [1, 2] {
            match timed(cwd, inst, false).await {
                Ok(()) => return Ok(()),
                Err(error) => tracing::warn!(%error, "retrying VM sync"),
            }
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
        timed(cwd, inst, false).await
    })
    .await
    .context("final VM sync timed out")??;
    fs::remove_file(pending)?;
    Ok(())
}

pub async fn desktop_sync(cwd: &Path) {
    let Ok(_guard) = workspace::TRANSFER.try_lock() else {
        return;
    };
    let _life = backend::VM_LIFECYCLE_LOCK.lock().await;
    let Some(inst) =
        backend::load_instance(cwd, "default").filter(|i| backend::guest_ready_for_project(cwd, i))
    else {
        return;
    };
    if std::env::var("NONOCLAW_VM_GITHUB_AUTH").as_deref() == Ok("app") {
        super::github::ensure(cwd, &inst).await;
    }
    if backend::is_native(cwd) {
        return;
    }
    let result = if backend::instance_dir(cwd, "default")
        .join("sync-pending")
        .exists()
    {
        flush(cwd, &inst, false).await
    } else if backend::settings_for(cwd).workspace_mode.as_deref() == Some("isolated") {
        timed(cwd, &inst, true).await
    } else {
        return;
    };
    if let Err(e) = result {
        tracing::warn!(error=%format!("{e:#}"),"isolated desktop sync pending");
    }
}

pub(super) fn expected(cwd: &Path, inst: &VmInstance, path: &str) -> nonoclaw_core::Result<Value> {
    let bytes = fs::read(backend::instance_dir(cwd, &inst.name).join("sync-v2.json"))
        .map_err(|e| nonoclaw_core::Error::Other(e.to_string()))?;
    let state: State =
        serde_json::from_slice(&bytes).map_err(|e| nonoclaw_core::Error::Other(e.to_string()))?;
    Ok(json!(state.base.get(path)))
}

pub fn sync_conflicts(cwd: &Path) -> Option<Value> {
    if backend::is_native(cwd) {
        return None;
    }
    let dir = backend::instance_dir(cwd, "default");
    let bytes = fs::read(dir.join("sync-v2.json")).ok()?;
    let state: State = serde_json::from_slice(&bytes).ok()?;
    if state.conflicts.is_empty() {
        return None;
    }
    Some(json!({"recovery":dir.join("conflicts"), "files":state.conflicts}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_manifests_cannot_reintroduce_excluded_paths() {
        assert!(!workspace::is_sync_path_allowed(".nonoclaw/plans/plan.md"));
        assert!(!workspace::is_sync_path_allowed(
            "node_modules/pkg/index.js"
        ));
        assert!(workspace::is_sync_path_allowed("src/main.rs"));
    }
    #[test]
    fn migration_only_accepts_the_final_shared_versions() {
        let project = tempfile::tempdir().unwrap();
        let cwd = project.path();
        let vm = tempfile::tempdir().unwrap();
        let dir = vm.path();
        let path = cwd.join("file");
        fs::write(&path, b"v1").unwrap();
        let mut state = State {
            base: host::scan(cwd).unwrap().files,
            executable: Some(BTreeSet::new()),
            ..Default::default()
        };
        // Old manifests can include paths that are no longer synchronized.
        state
            .base
            .insert(".code-review-graph/old.db".into(), "old".into());
        let manifest = dir.join("sync-v2.json");
        save(&manifest, &state).unwrap();
        verify_migration(cwd, dir).unwrap();
        fs::write(&path, b"v2").unwrap();
        assert!(verify_migration(cwd, dir).is_err());
        fs::remove_file(&path).unwrap();
        assert!(verify_migration(cwd, dir).is_err());
        fs::write(&path, b"v1").unwrap();
        fs::write(cwd.join("new"), b"new").unwrap();
        assert!(verify_migration(cwd, dir).is_err());
        fs::remove_file(cwd.join("new")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(verify_migration(cwd, dir).is_err());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        verify_migration(cwd, dir).unwrap();
        fs::write(dir.join("sync-pending"), "").unwrap();
        assert!(verify_migration(cwd, dir).is_err());
    }

    #[test]
    fn recovery_reuse_checks_both_content_and_deletion() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        let versions = Pair {
            host: None,
            guest: Some(format!("{:x}", Sha256::digest(b"vm"))),
        };
        fs::write(
            dir.join("info.json"),
            serde_json::to_vec(&json!({"path":"a","versions":versions})).unwrap(),
        )
        .unwrap();
        fs::write(dir.join("guest"), b"vm").unwrap();
        assert!(backup_valid(dir, "a", &versions));
        assert!(!backup_valid(dir, "b", &versions));
        fs::write(dir.join("host"), b"unexpected").unwrap();
        assert!(!backup_valid(dir, "a", &versions));
        fs::remove_file(dir.join("host")).unwrap();
        fs::write(dir.join("guest"), b"changed").unwrap();
        assert!(!backup_valid(dir, "a", &versions));
    }

    #[test]
    fn execute_bit_participates_in_three_way_sync() {
        let plain = Some(("same", false));
        let script = Some(("same", true));
        assert_eq!(change(plain, plain, script, false), Change::Download);
        assert_eq!(change(plain, script, plain, false), Change::Upload);
        assert_eq!(
            change(plain, script, Some(("edit", false)), false),
            Change::Conflict
        );
        let old: State =
            serde_json::from_str(r#"{"base":{},"conflicts":{},"pending":{}}"#).unwrap();
        assert!(old.checkout.is_empty() && old.executable.is_none());
    }

    #[test]
    fn three_way_merge_preserves_divergent_edits_and_deletions() {
        use Change::*;
        let (a, b, c) = ("base".to_owned(), "host".to_owned(), "guest".to_owned());
        let (a, b, c) = (Some(&a), Some(&b), Some(&c));
        for (base, h, g, expected) in [
            (a, a, c, Download),
            (a, b, a, Upload),
            (a, b, c, Conflict),
            (a, b, b, Equal),
            (None, None, c, Download),
            (None, b, None, Upload),
            (None, b, c, Conflict),
            (a, None, a, Upload),
            (a, a, None, Download),
            (a, b, None, Conflict),
            (a, None, c, Conflict),
            (a, None, None, Equal),
        ] {
            assert_eq!(change(base, h, g, false), expected);
        }
        assert_eq!(change(a, a, c, true), Conflict);
        assert_eq!(change(a, c, c, true), Equal);
    }
}
