//! Project information, file-tree, Git, and safe file-opening service.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use nonoclaw_engine::ResolvedConfig;
use nonoclaw_tools::ToolRegistry;
use tokio::sync::Mutex;

use super::project_context::ProjectContext;
use super::protocol::FileEntry;
use crate::project_info::{gather, ProjectInfo};

const FILE_TREE_SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".cache",
    ".turbo",
    "__pycache__",
    ".venv",
    "venv",
    ".idea",
    ".gradle",
    ".dart_tool",
];
const FILE_TREE_MAX_DEPTH: u32 = 10;
const FILE_TREE_INITIAL_DEPTH: u32 = 1;
const FILE_TREE_MAX_ENTRIES: usize = 10_000;
const BALANCE_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);
const GIT_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(3);
const MODELS_HEALTH_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(30);

struct BalanceCache {
    cwd: PathBuf,
    fingerprint: u64,
    fetched_at: std::time::Instant,
    balances: Vec<nonoclaw_engine::ProviderBalance>,
}

struct GitCache {
    cwd: PathBuf,
    fetched_at: std::time::Instant,
    snapshot: nonoclaw_tools::vm::git::Snapshot,
}

struct ModelsHealthCache {
    cwd: PathBuf,
    fetched_at: std::time::Instant,
    results: Vec<super::protocol::ModelHealthEntry>,
}

/// Single owner for project snapshots. The refresh gate explicitly deduplicates
/// concurrent git/config/skills scans without holding registry or WebSocket
/// locks across disk or Git awaits.
pub(super) struct ProjectService {
    registry: Arc<ToolRegistry>,
    public_url: Option<String>,
    refresh_gate: Mutex<()>,
    balance_gate: Mutex<()>,
    balance_cache: Mutex<Option<BalanceCache>>,
    git_cache: Mutex<Option<GitCache>>,
    models_health_cache: Mutex<Option<ModelsHealthCache>>,
    system_cache: Mutex<Option<nonoclaw_engine::RuntimeProbeReport>>,
    system_generation: std::sync::atomic::AtomicU64,
}

impl ProjectService {
    pub(super) fn new(registry: Arc<ToolRegistry>, public_url: Option<String>) -> Self {
        Self {
            registry,
            public_url,
            refresh_gate: Mutex::new(()),
            balance_gate: Mutex::new(()),
            balance_cache: Mutex::new(None),
            git_cache: Mutex::new(None),
            models_health_cache: Mutex::new(None),
            system_cache: Mutex::new(None),
            system_generation: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub(super) async fn file_tree_for(
        &self,
        project: &ProjectContext,
    ) -> Result<Vec<FileEntry>, String> {
        let cwd = project.cwd();
        if !nonoclaw_tools::vm::project::is_native(cwd) {
            return Ok(build_file_tree(cwd, FILE_TREE_INITIAL_DEPTH));
        }
        let tree = nonoclaw_tools::vm::project::native_files(
            cwd,
            None,
            FILE_TREE_SKIP_DIRS,
            FILE_TREE_INITIAL_DEPTH,
            FILE_TREE_MAX_ENTRIES,
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
        serde_json::from_str(&tree).map_err(|_| "无法解析 VM 文件列表".into())
    }

    pub(super) async fn file_tree_expand_for(
        &self,
        project: &ProjectContext,
        path: &str,
    ) -> Result<Vec<FileEntry>, String> {
        let cwd = project.cwd();
        if !nonoclaw_tools::vm::project::is_native(cwd) {
            return Ok(build_file_tree_at(
                cwd,
                path,
                Path::new(path).components().count() as u32 + 1,
            ));
        }
        let tree = nonoclaw_tools::vm::project::native_files(
            cwd,
            Some(path),
            FILE_TREE_SKIP_DIRS,
            std::cmp::min(
                FILE_TREE_MAX_DEPTH,
                Path::new(path).components().count() as u32 + 1,
            ),
            FILE_TREE_MAX_ENTRIES,
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
        serde_json::from_str(&tree).map_err(|_| "无法解析 VM 文件列表".into())
    }

    pub(super) async fn snapshot_for(
        &self,
        project: Arc<ProjectContext>,
        model: &str,
    ) -> ProjectInfo {
        let started = std::time::Instant::now();
        let _refresh = self.refresh_gate.lock().await;
        let config = project.config();
        let mut on_update = |_report: nonoclaw_engine::RuntimeProbeReport| {};
        let info = self
            .gather_with(
                &project,
                model,
                config,
                false,
                None,
                &mut on_update,
                Vec::new(),
            )
            .await;
        tracing::info!(
            elapsed_ms = started.elapsed().as_millis() as u64,
            project = %project.cwd().display(),
            "initial project snapshot ready"
        );
        info
    }

    pub(super) async fn refresh_for<F>(
        &self,
        project: Arc<ProjectContext>,
        model: &str,
        mut on_update: F,
    ) -> ProjectInfo
    where
        F: FnMut(nonoclaw_engine::RuntimeProbeReport) + Send,
    {
        let observed_generation = self
            .system_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let _refresh = self.refresh_gate.lock().await;
        project
            .skills_manager()
            .write()
            .unwrap()
            .rescan(project.cwd());
        let config = project.config().reload();
        config.log_diagnostics();
        self.gather_with(
            &project,
            model,
            &config,
            true,
            Some(observed_generation),
            &mut on_update,
            Vec::new(),
        )
        .await
    }

    /// Query provider balances only after an explicit client request. A
    /// The latest result is keyed by project and resolved billing config, so
    /// a project switch or credential change never reuses the wrong balance.
    /// The balance gate deduplicates concurrent requests from multiple clients.
    pub(super) async fn balances_for(
        &self,
        project: Arc<ProjectContext>,
        force: bool,
    ) -> Vec<nonoclaw_engine::ProviderBalance> {
        // Reload only for the explicit balance action so settings edits take
        // effect immediately without putting reload work on startup.
        let config = project.config().reload();
        let entries = config.provider_billing_entries();
        if entries.is_empty() {
            return Vec::new();
        }
        let fingerprint = balance_fingerprint(&entries);
        let requested_at = std::time::Instant::now();
        if !force {
            let cache = self.balance_cache.lock().await;
            if let Some(cache) = cache.as_ref().filter(|cache| {
                cache.cwd == project.cwd()
                    && cache.fingerprint == fingerprint
                    && cache.fetched_at.elapsed() < BALANCE_CACHE_TTL
            }) {
                return cache.balances.clone();
            }
        }

        let _query = self.balance_gate.lock().await;
        let cache = self.balance_cache.lock().await;
        if let Some(cache) = cache.as_ref().filter(|cache| {
            cache.cwd == project.cwd()
                && cache.fingerprint == fingerprint
                && cache.fetched_at.elapsed() < BALANCE_CACHE_TTL
                // A forced request that was already waiting when another
                // query completed should reuse that newer result.
                && (!force || cache.fetched_at >= requested_at)
        }) {
            return cache.balances.clone();
        }
        drop(cache);

        let started = std::time::Instant::now();
        let balances = self
            .fetch_balances_with_timeout(&config, Some(std::time::Duration::from_secs(35)))
            .await;
        tracing::info!(
            elapsed_ms = started.elapsed().as_millis() as u64,
            project = %project.cwd().display(),
            providers = entries.len(),
            results = balances.len(),
            "provider balance lookup finished"
        );
        // Do not cache a total outage. This makes the next explicit click a
        // useful retry while successful or partial results stay stable for a
        // short period.
        *self.balance_cache.lock().await =
            balances
                .iter()
                .any(|balance| balance.ok)
                .then(|| BalanceCache {
                    cwd: project.cwd().to_path_buf(),
                    fingerprint,
                    fetched_at: std::time::Instant::now(),
                    balances: balances.clone(),
                });
        balances
    }

    async fn fetch_balances_with_timeout(
        &self,
        config: &ResolvedConfig,
        timeout: Option<std::time::Duration>,
    ) -> Vec<nonoclaw_engine::ProviderBalance> {
        let entries = config.provider_billing_entries();
        if entries.is_empty() {
            return vec![];
        }
        let query = crate::billing::query_balances(&entries);
        match timeout {
            Some(limit) => match tokio::time::timeout(limit, query).await {
                Ok(balances) => balances,
                Err(_) => {
                    tracing::warn!(
                        timeout_ms = limit.as_millis() as u64,
                        providers = entries.len(),
                        "provider balance lookup timed out"
                    );
                    vec![]
                }
            },
            None => query.await,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn gather_with(
        &self,
        project: &ProjectContext,
        model: &str,
        config: &ResolvedConfig,
        force_probe: bool,
        observed_generation: Option<u64>,
        on_update: &mut (dyn FnMut(nonoclaw_engine::RuntimeProbeReport) + Send),
        provider_balances: Vec<nonoclaw_engine::ProviderBalance>,
    ) -> ProjectInfo {
        let fingerprint = config.executable_fingerprint();
        let cached = self.system_cache.lock().await.clone();
        let current_generation = self
            .system_generation
            .load(std::sync::atomic::Ordering::Acquire);
        let concurrent_refresh_completed = force_probe
            && observed_generation.is_some_and(|observed| observed != current_generation);
        let system = if cached
            .as_ref()
            .is_some_and(|report| report.fingerprint == fingerprint)
            && (!force_probe || concurrent_refresh_completed)
        {
            cached.expect("matching cached report")
        } else {
            let report =
                nonoclaw_engine::probe_runtime_with_updates(config, cached.as_ref(), on_update)
                    .await;
            *self.system_cache.lock().await = Some(report.clone());
            self.system_generation
                .fetch_add(1, std::sync::atomic::Ordering::Release);
            report
        };
        let (skills, extensions, diagnostics) = {
            let manager = project.skills_manager().read().unwrap();
            (
                manager.all_active(),
                manager.descriptors(),
                manager.diagnostics(),
            )
        };
        gather(
            project.cwd(),
            model,
            &self.registry,
            config,
            project.config(),
            system,
            self.public_url.clone(),
            &skills,
            &extensions,
            &diagnostics,
            provider_balances,
        )
        .await
    }

    pub(super) async fn git_show_for(&self, project: &ProjectContext, sha: &str) -> Option<String> {
        crate::project_info::git_show(project.cwd(), sha).await
    }

    pub(super) async fn git_for(
        &self,
        project: &ProjectContext,
        force: bool,
    ) -> nonoclaw_tools::vm::git::Snapshot {
        if !force {
            let cache = self.git_cache.lock().await;
            if let Some(cache) = cache.as_ref().filter(|cache| {
                cache.cwd == project.cwd() && cache.fetched_at.elapsed() < GIT_CACHE_TTL
            }) {
                return cache.snapshot.clone();
            }
        }
        let snapshot = nonoclaw_tools::vm::git::snapshot(project.cwd()).await;
        *self.git_cache.lock().await = Some(GitCache {
            cwd: project.cwd().to_path_buf(),
            fetched_at: std::time::Instant::now(),
            snapshot: snapshot.clone(),
        });
        snapshot
    }

    pub(super) async fn cached_models_health(
        &self,
        cwd: &Path,
    ) -> Option<Vec<super::protocol::ModelHealthEntry>> {
        let cache = self.models_health_cache.lock().await;
        cache
            .as_ref()
            .filter(|cache| {
                cache.cwd == cwd && cache.fetched_at.elapsed() < MODELS_HEALTH_CACHE_TTL
            })
            .map(|cache| cache.results.clone())
    }

    pub(super) async fn store_models_health(
        &self,
        cwd: &Path,
        results: Vec<super::protocol::ModelHealthEntry>,
    ) {
        *self.models_health_cache.lock().await = Some(ModelsHealthCache {
            cwd: cwd.to_path_buf(),
            fetched_at: std::time::Instant::now(),
            results,
        });
    }

    pub(super) fn tool_schema(&self, name: &str) -> Option<serde_json::Value> {
        self.registry.find(name).map(|tool| tool.input_schema())
    }

    pub(super) async fn open_for(
        &self,
        project: &ProjectContext,
        relative: &str,
        force_code: bool,
    ) -> std::io::Result<()> {
        if nonoclaw_tools::vm::project::is_native(project.cwd()) {
            let relative = Path::new(relative)
                .strip_prefix(project.cwd())
                .ok()
                .and_then(Path::to_str)
                .unwrap_or(relative);
            return nonoclaw_tools::vm::project::native_open_file(project.cwd(), relative)
                .await
                .map_err(std::io::Error::other);
        }
        let roots = open_roots(project.cwd());
        let full = resolve_within(&roots, relative).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "path outside allowed roots",
            )
        })?;
        if !full.exists() {
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::File::create(&full)?;
        }
        if force_code {
            tokio::process::Command::new("code")
                .arg(full)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map(|_| ())
        } else {
            open_with_default(&full)
        }
    }
}

fn balance_fingerprint(entries: &[(String, nonoclaw_engine::ProviderBillingEntry)]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for (provider, entry) in entries {
        provider.hash(&mut hasher);
        entry.balance_url.hash(&mut hasher);
        // Include the credential without retaining it in the cache. A key
        // rotation must invalidate the previous result.
        entry.api_key.hash(&mut hasher);
    }
    hasher.finish()
}

fn build_file_tree(root: &Path, max_depth: u32) -> Vec<FileEntry> {
    let mut entries = Vec::new();
    let mut count = 0;
    walk_dir(root, root, 0, max_depth, &mut entries, &mut count);
    entries
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    depth: u32,
    max_depth: u32,
    out: &mut Vec<FileEntry>,
    count: &mut usize,
) {
    if depth >= max_depth || *count >= FILE_TREE_MAX_ENTRIES {
        return;
    }
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut items: Vec<_> = read.filter_map(Result::ok).collect();
    items.sort_by(|left, right| {
        let left_dir = left.file_type().is_ok_and(|kind| kind.is_dir());
        let right_dir = right.file_type().is_ok_and(|kind| kind.is_dir());
        right_dir.cmp(&left_dir).then_with(|| {
            left.file_name()
                .to_string_lossy()
                .to_lowercase()
                .cmp(&right.file_name().to_string_lossy().to_lowercase())
        })
    });
    for entry in items {
        if *count >= FILE_TREE_MAX_ENTRIES {
            break;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        // NonoClaw's own config directory stays visible — it holds the files
        // (NONOCLAW.md, settings, skills, rules, prompts, agents) that this UI
        // is designed to surface and edit.
        let is_nonoclaw_config = name == ".nonoclaw";
        if (name.starts_with('.') && !is_nonoclaw_config)
            || is_dir && FILE_TREE_SKIP_DIRS.contains(&name.as_str())
        {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(root).map(Path::to_path_buf) else {
            continue;
        };
        out.push(FileEntry {
            path: relative.to_string_lossy().replace('\\', "/"),
            name,
            is_dir,
            depth,
        });
        *count += 1;
        if is_dir {
            walk_dir(root, &entry.path(), depth + 1, max_depth, out, count);
        }
    }
}

fn build_file_tree_at(root: &Path, relative: &str, max_depth: u32) -> Vec<FileEntry> {
    let target = Path::new(relative);
    if target.is_absolute()
        || target
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        || target
            .components()
            .any(|part| matches!(part, std::path::Component::Normal(name) if name == ".git"))
    {
        return Vec::new();
    }
    let dir = root.join(target);
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut entries = Vec::new();
    let mut count = 0;
    walk_dir(
        root,
        &dir,
        target.components().count() as u32,
        max_depth,
        &mut entries,
        &mut count,
    );
    entries
}

fn resolve_within(roots: &[PathBuf], relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    if !path.is_absolute()
        && path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return None;
    }
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        roots.first()?.join(path)
    };
    let mut ancestor = joined;
    let mut tail = Vec::new();
    loop {
        match ancestor.canonicalize() {
            Ok(canonical) => {
                ancestor = canonical;
                break;
            }
            Err(_) => {
                tail.push(ancestor.file_name()?.to_os_string());
                ancestor = ancestor.parent()?.to_path_buf();
            }
        }
    }
    if !roots.iter().any(|root| ancestor.starts_with(root)) {
        return None;
    }
    for component in tail.into_iter().rev() {
        ancestor.push(component);
    }
    Some(ancestor)
}

fn open_roots(cwd: &Path) -> Vec<PathBuf> {
    let mut roots = vec![cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf())];
    if let Some(home) = crate::project_info::nonoclaw_home() {
        if let Ok(home) = home.canonicalize() {
            roots.push(home);
        }
    }
    roots
}

fn open_with_default(path: &Path) -> std::io::Result<()> {
    // Stdio to null: browsers/VS Code (via xdg-open or `code`) attach helper
    // processes that inherit this terminal's stdio and can spray Chromium
    // zygote chatter into the serve console (harmless, but looks like our
    // crash). See open_url_in_browser in connection.rs for the full story.
    #[cfg(target_os = "macos")]
    return tokio::process::Command::new("open")
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ());
    #[cfg(target_os = "windows")]
    return tokio::process::Command::new("cmd")
        .args(["/C", "start", "", &path.to_string_lossy()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ());
    #[cfg(all(unix, not(target_os = "macos")))]
    return tokio::process::Command::new("xdg-open")
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .or_else(|_| {
            tokio::process::Command::new("code")
                .arg(path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
        })
        .map(|_| ());
    #[allow(unreachable_code)]
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "no opener configured for this platform",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_within_rejects_parent_traversal() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        assert!(resolve_within(std::slice::from_ref(&root), "../outside").is_none());

        let sibling = root.parent().unwrap().join(format!(
            "{}-sibling",
            root.file_name().unwrap().to_string_lossy()
        ));
        std::fs::create_dir_all(&sibling).unwrap();
        assert!(resolve_within(
            std::slice::from_ref(&root),
            sibling.to_string_lossy().as_ref()
        )
        .is_none());
        assert_eq!(
            resolve_within(std::slice::from_ref(&root), "new/nested.txt"),
            Some(root.join("new/nested.txt"))
        );
        std::fs::remove_dir_all(sibling).ok();
    }

    #[cfg(unix)]
    #[test]
    fn resolve_within_rejects_symlink_escape_for_existing_and_new_children() {
        use std::os::unix::fs::symlink;

        let root_dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), root_dir.path().join("escape")).unwrap();
        let root = root_dir.path().canonicalize().unwrap();
        assert!(resolve_within(std::slice::from_ref(&root), "escape").is_none());
        assert!(resolve_within(&[root], "escape/new.txt").is_none());
    }

    #[test]
    fn file_tree_omits_hidden_and_generated_directories() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("visible.txt"), "ok").unwrap();
        std::fs::create_dir(temp.path().join("target")).unwrap();
        std::fs::write(temp.path().join("target/hidden.txt"), "no").unwrap();
        let entries = build_file_tree(temp.path(), FILE_TREE_MAX_DEPTH);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "visible.txt");
    }

    #[test]
    fn file_tree_keeps_nonoclaw_config_dir_but_hides_other_dotfiles() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join(".nonoclaw/rules")).unwrap();
        std::fs::write(temp.path().join(".nonoclaw/NONOCLAW.md"), "cfg").unwrap();
        std::fs::write(temp.path().join(".nonoclaw/rules/a.md"), "rule").unwrap();
        std::fs::write(temp.path().join(".gitignore"), "x").unwrap();
        std::fs::write(temp.path().join("visible.txt"), "ok").unwrap();
        let entries = build_file_tree(temp.path(), FILE_TREE_MAX_DEPTH);
        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.contains(&".nonoclaw"));
        assert!(paths.contains(&".nonoclaw/NONOCLAW.md"));
        assert!(paths.contains(&".nonoclaw/rules/a.md"));
        assert!(!paths.contains(&".gitignore"));
        assert!(paths.contains(&"visible.txt"));
    }
}
