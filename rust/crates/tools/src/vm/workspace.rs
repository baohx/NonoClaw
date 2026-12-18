//! Structured file operations executed inside the selected VM workspace.
use crate::vm::{
    backend::{guest_ready_for_project, load_instance, load_vm_settings},
    ssh,
};
use nonoclaw_core::{Error, Result};
use serde_json::Value;
use sha2::Digest;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

const WORKSPACE: &str = "/workspace";

// Isolated VMs need the source tree and user-authored assets. Dependency
// installs, compiler outputs, caches, and NonoClaw's own state are either
// reproducible or private to the host. Copying them made small projects fill
// an 8 GiB guest disk before the agent could start working.
const SYNC_EXCLUDED_DIRS: &[&str] = &[
    ".nonoclaw",
    "node_modules",
    "target",
    ".cache",
    "coverage",
    ".next",
];

fn is_sync_excluded(name: &std::ffi::OsStr) -> bool {
    SYNC_EXCLUDED_DIRS
        .iter()
        .any(|excluded| name == std::ffi::OsStr::new(excluded))
}

fn isolated(settings: &crate::vm::VmSettings) -> bool {
    settings.workspace_mode.as_deref() == Some("isolated")
}

pub fn workspace_root(cwd: &Path) -> String {
    let name = cwd
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("project");
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("/workspace/{safe}")
}

fn host_path_for_input(cwd: &Path, raw: &str, isolated: bool) -> PathBuf {
    let guest_root = if isolated {
        workspace_root(cwd)
    } else {
        WORKSPACE.to_string()
    };
    let raw_path = Path::new(raw);
    if raw_path.is_absolute() {
        if raw_path == Path::new(&guest_root) {
            return cwd.to_path_buf();
        }
        if let Ok(relative) = raw_path.strip_prefix(&guest_root) {
            return cwd.join(relative);
        }
        return raw_path.to_path_buf();
    }

    // Older isolated-mode Glob responses used `project-name/file` after
    // stripping only `/workspace/`. Accept that shape while the model's
    // context still contains it, but keep ordinary project-relative paths
    // unchanged when they already resolve on the host.
    if isolated {
        let guest_name = guest_root.strip_prefix("/workspace/").unwrap_or_default();
        if !guest_name.is_empty()
            && raw_path.starts_with(guest_name)
            && !cwd.join(raw_path).exists()
        {
            if let Ok(relative) = raw_path.strip_prefix(guest_name) {
                return cwd.join(relative);
            }
        }
    }
    cwd.join(raw_path)
}

pub fn display_guest_path(cwd: &Path, path: &str, isolated: bool) -> String {
    let root = if isolated {
        workspace_root(cwd)
    } else {
        WORKSPACE.to_string()
    };
    path.strip_prefix(&format!("{root}/"))
        .or_else(|| path.strip_prefix(&root))
        .unwrap_or(path)
        .trim_start_matches('/')
        .to_string()
}

pub fn display_guest_search_output(cwd: &Path, output: &str, isolated: bool) -> String {
    let root = if isolated {
        workspace_root(cwd)
    } else {
        WORKSPACE.to_string()
    };
    let prefix = format!("{root}/");
    output
        .lines()
        .map(|line| {
            if let Some(rest) = line.strip_prefix(&prefix) {
                format!("{rest}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
const PY: &str = r#"import binascii,fnmatch,hashlib,json,os,pathlib,re,subprocess,sys,time
q=json.loads(bytes.fromhex(sys.argv[1]))
def fail(s): print(json.dumps({'ok':False,'error':s})); sys.exit(0)
if q.get('version') != 1: fail('unsupported VmWorkspace protocol version')
def path(s):
 p=os.path.abspath(s); root=os.path.abspath('/workspace')
 if p != root and not p.startswith(root+os.sep): fail('path outside /workspace')
 return p
def digest(b): return hashlib.sha256(b).hexdigest()
def main():
 op=q.get('op'); p=path(q.get('path',''))
 if op=='read':
  try: b=open(p,'rb').read()
  except Exception as e: fail(str(e))
  if b[:8000].find(b'\0')>=0: return {'ok':True,'binary':True,'path':p}
  text=b.decode('utf-8','replace'); lines=text.splitlines(); start=max(0,int(q.get('offset',1))-1); limit=min(int(q.get('limit',2000)),2000)
  out=[]
  for i,line in list(enumerate(lines))[start:start+limit]: out.append(f'{i+1:>6}\t{line[:4000]}'+(f'…[{len(line)-4000} chars truncated]' if len(line)>4000 else ''))
  return {'ok':True,'data':'\n'.join(out)+'\n' if out else ('<system-reminder>File exists but is empty: '+p+'</system-reminder>' if not text else ''),'hash':digest(b),'raw':text,'path':p}
 if op=='write':
  data=bytes.fromhex(q.get('content','')); old=bytes.fromhex(q['expected_hash']) if q.get('expected_hash') else None
  try: current=open(p,'rb').read() if os.path.exists(p) else None
  except Exception as e: fail(f'write read {p}: {e}')
  if old is not None and current!=old: fail('file changed since it was read')
  try:
   os.makedirs(os.path.dirname(p),exist_ok=True); tmp=p+'.nonoclaw-tmp'
   open(tmp,'wb').write(data); os.replace(tmp,p)
  except Exception as e: fail(f'write replace {p}: {e}')
  return {'ok':True,'hash':digest(data),'bytes':len(data),'path':p}
 if op=='edit':
  try: data=open(p,'rb').read(); text=data.decode('utf-8')
  except Exception as e: fail(f'edit read {p}: {e}')
  if q.get('expected_hash') and digest(data)!=q['expected_hash']: fail('file changed since it was read')
  old=q.get('old_string',''); new=q.get('new_string','')
  if q.get('line_index') is not None:
   lines=text.splitlines(True); i=int(q['line_index'])
   if i < 0 or i >= len(lines): fail('hash_line did not identify a current line')
   lines[i]=new+('\\n' if lines[i].endswith('\\n') else ''); result=''.join(lines)
  else:
   n=text.count(old)
   if n==0: fail('old_string not found')
   if n>1 and not q.get('replace_all'): fail('old_string is not unique')
   result=text.replace(old,new) if q.get('replace_all') else text.replace(old,new,1)
  try:
   out=result.encode(); tmp=p+'.nonoclaw-tmp'; open(tmp,'wb').write(out); os.replace(tmp,p)
  except Exception as e: fail(f'edit replace {p}: {e}')
  return {'ok':True,'hash':digest(out),'path':p}
 if op=='glob':
  base=path(q.get('base','/workspace')); pattern=q.get('pattern','**/*'); rows=[]
  for x in pathlib.Path(base).rglob('*'):
   if x.is_file() and fnmatch.fnmatch(str(x.relative_to(base)),pattern): rows.append((x.stat().st_mtime,str(x)))
  return {'ok':True,'paths':[x[1] for x in sorted(rows,reverse=True)]}
 if op=='grep':
  args=['rg','--color','never','--no-heading']+q.get('args',[])+[q.get('pattern',''),path(q.get('base','/workspace'))]
  r=subprocess.run(args,text=True,capture_output=True,timeout=120); return {'ok':True,'code':r.returncode,'data':r.stdout,'error':r.stderr}
 fail('unknown workspace operation')
try: print(json.dumps(main() or {'ok':True}))
except Exception as e: fail(str(e))
"#;

pub async fn run(cwd: &Path, request: Value, cancel: &CancellationToken) -> Result<Option<Value>> {
    let settings = load_vm_settings();
    if cfg!(test) {
        return Ok(None);
    }
    if settings.default_execution.as_deref() != Some("vm") {
        return Ok(None);
    }
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let inst = load_instance(cwd, "default")
        .ok_or_else(|| unavailable("VM instance `default` is unavailable. Run Vm ensure first."))?;
    if !guest_ready_for_project(cwd, &inst) {
        return Err(unavailable(
            "VM workspace is not ready for this project. Run Vm ensure first.",
        ));
    }
    let mut request = request;
    request["version"] = Value::from(1);
    if isolated(&settings) {
        sync_in(cwd, &inst).await?;
    }
    let encoded = serde_json::to_vec(&request)
        .map_err(|e| Error::Tool {
            tool: "VmWorkspace".into(),
            message: e.to_string(),
        })?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let command = format!("python3 -c {} {}", shell_quote(PY), shell_quote(&encoded));
    let (code, output) = ssh::exec(cwd, &inst, &command, 120)
        .await
        .map_err(unavailable)?;
    if code != 0 {
        return Err(unavailable(format!(
            "VM workspace exited with code {code}: {output}"
        )));
    }
    let value: Value = serde_json::from_str(output.trim())
        .map_err(|e| unavailable(format!("invalid VM workspace response: {e}")))?;
    if isolated(&settings) && matches!(request["op"].as_str(), Some("write") | Some("edit")) {
        sync_out(cwd, &inst).await?;
    }
    Ok(Some(value))
}

pub fn project_path(cwd: &Path, raw: &str) -> Result<String> {
    let isolated_mode = isolated(&load_vm_settings());
    let path = host_path_for_input(cwd, raw, isolated_mode);
    let path = path.canonicalize().unwrap_or(path);
    if !path.starts_with(cwd) {
        return Err(Error::Tool {
            tool: "VmWorkspace".into(),
            message: "VM file tools only allow paths inside the current project".into(),
        });
    }
    let root = if isolated_mode {
        workspace_root(cwd)
    } else {
        WORKSPACE.to_string()
    };
    Ok(format!(
        "{root}/{}",
        path.strip_prefix(cwd).unwrap_or(Path::new(".")).display()
    ))
}
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
fn unavailable(message: impl Into<String>) -> Error {
    Error::Tool {
        tool: "VmWorkspace".into(),
        message: message.into(),
    }
}

fn manifest_path(cwd: &Path) -> PathBuf {
    cwd.join(".nonoclaw/vm/default/workspace-manifest.json")
}

fn host_manifest(root: &Path) -> std::io::Result<BTreeMap<String, String>> {
    fn visit(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_name() == ".nonoclaw" {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                if is_sync_excluded(&entry.file_name()) {
                    continue;
                }
                visit(root, &path, out)?;
            } else if path.is_file() {
                let bytes = std::fs::read(&path)?;
                let hash = format!("{:x}", sha2::Sha256::digest(&bytes));
                out.insert(
                    path.strip_prefix(root)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .into_owned(),
                    hash,
                );
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out)?;
    Ok(out)
}

async fn guest_manifest(
    cwd: &Path,
    inst: &crate::vm::VmInstance,
    root: &str,
) -> Result<BTreeMap<String, String>> {
    let command = format!(
        "find {} -type f -not -path '*/.nonoclaw/*' -print0 | xargs -0 sha256sum",
        shell_quote(root)
    );
    let (code, output) = ssh::exec(cwd, inst, &command, 120)
        .await
        .map_err(unavailable)?;
    if code != 0 {
        return Err(unavailable(format!("guest manifest failed: {output}")));
    }
    let mut out = BTreeMap::new();
    for line in output.lines() {
        let Some((hash, path)) = line.split_once("  ") else {
            continue;
        };
        let prefix = format!("{root}/");
        if let Some(relative) = path.strip_prefix(&prefix) {
            out.insert(relative.to_string(), hash.to_string());
        }
    }
    Ok(out)
}

pub async fn sync_in(cwd: &Path, inst: &crate::vm::VmInstance) -> Result<()> {
    let root = workspace_root(cwd);
    let base = host_manifest(cwd).map_err(|e| unavailable(e.to_string()))?;
    // A failed download must not strand a multi-gigabyte staging tree on the
    // host. It is generated data and can always be recreated.
    let local_sync_root = cwd.join(".nonoclaw/vm");
    tokio::fs::remove_dir_all(local_sync_root.join("sync-out"))
        .await
        .ok();
    tokio::fs::remove_dir_all(local_sync_root.join("sync-in"))
        .await
        .ok();
    if let Some(parent) = manifest_path(cwd).parent() {
        std::fs::create_dir_all(parent).map_err(|e| unavailable(e.to_string()))?;
    }
    std::fs::write(
        manifest_path(cwd),
        serde_json::to_vec_pretty(&base).unwrap(),
    )
    .map_err(|e| unavailable(e.to_string()))?;
    // Reclaim reproducible state left by commands from earlier runs. These
    // caches are outside the project workspace, so clearing them is safe and
    // prevents an already-used 8 GiB instance from staying full forever.
    let (cleanup_code, cleanup_output) = ssh::exec(
        cwd,
        inst,
        "used=$(df -Pk / | awk 'NR==2 {gsub(\"%\",\"\",$5); print $5}'); if [ \"${used:-0}\" -ge 85 ]; then rm -rf /root/.cargo/registry /root/.npm/_cacache /root/.cache /tmp/nonoclaw-* 2>/dev/null || true; fi",
        60,
    )
    .await
    .map_err(unavailable)?;
    if cleanup_code != 0 {
        return Err(unavailable(format!(
            "clean VM caches failed: {cleanup_output}"
        )));
    }
    ssh::exec(
        cwd,
        inst,
        &format!(
            "mkdir -p /workspace && rm -rf {} && mkdir -p {}",
            shell_quote(&root),
            shell_quote(&root)
        ),
        30,
    )
    .await
    .map_err(unavailable)?;
    let staging_parent = cwd.join(".nonoclaw/vm/sync-in");
    let staging = staging_parent.join(cwd.file_name().unwrap_or_default());
    tokio::fs::remove_dir_all(&staging_parent).await.ok();
    tokio::fs::create_dir_all(&staging_parent)
        .await
        .map_err(|e| unavailable(e.to_string()))?;
    copy_tree_filtered(cwd, &staging).map_err(|e| unavailable(e.to_string()))?;
    ssh::put(cwd, inst, &staging, "/workspace/")
        .await
        .map_err(unavailable)?;
    tokio::fs::remove_dir_all(&staging_parent).await.ok();
    // `scp -r` does not provide a stable ownership/mode contract across the
    // guest images used by QEMU and Firecracker. Normalize the isolated copy
    // before a file bridge operation can replace a file through a sibling
    // temporary path. This is intentionally limited to the VM copy.
    let (code, output) = ssh::exec(
        cwd,
        inst,
        &format!(
            "find {} -type d -exec chmod u+rwx {{}} +; find {} -type f -exec chmod u+rw {{}} +",
            shell_quote(&root),
            shell_quote(&root)
        ),
        60,
    )
    .await
    .map_err(unavailable)?;
    if code != 0 {
        return Err(unavailable(format!(
            "normalize VM workspace permissions failed: {output}"
        )));
    }
    Ok(())
}

pub async fn sync_out(cwd: &Path, inst: &crate::vm::VmInstance) -> Result<()> {
    let root = workspace_root(cwd);
    let base: BTreeMap<String, String> = std::fs::read(manifest_path(cwd))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let current = host_manifest(cwd).map_err(|e| unavailable(e.to_string()))?;
    // Discard reproducible build/dependency trees before downloading the guest
    // workspace. They are deliberately excluded from the host manifest and
    // must not consume the VM or the temporary sync-out directory.
    let cleanup = format!(
        "find {} -type d \\( {} \\) -prune -exec rm -rf {{}} +",
        shell_quote(&root),
        SYNC_EXCLUDED_DIRS
            .iter()
            .map(|name| format!("-name {}", shell_quote(name)))
            .collect::<Vec<_>>()
            .join(" -o ")
    );
    let _ = ssh::exec(cwd, inst, &cleanup, 60).await;
    let guest = guest_manifest(cwd, inst, &root).await?;
    if current != base {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let conflict = cwd.join(format!(".nonoclaw/vm/conflicts/{stamp}"));
        std::fs::create_dir_all(&conflict).map_err(|e| unavailable(e.to_string()))?;
        if let Err(error) = ssh::get(cwd, inst, &root, &conflict).await {
            return Err(unavailable(format!(
                "save VM conflict copy failed: {error}"
            )));
        }
        return Err(unavailable(format!(
            "project changed during VM execution; guest copy saved in {}",
            conflict.display()
        )));
    }
    let temp = cwd.join(".nonoclaw/vm/sync-out");
    tokio::fs::remove_dir_all(&temp).await.ok();
    tokio::fs::create_dir_all(&temp)
        .await
        .map_err(|e| unavailable(e.to_string()))?;
    if let Err(error) = ssh::get(cwd, inst, &root, &temp).await {
        tokio::fs::remove_dir_all(&temp).await.ok();
        return Err(unavailable(format!(
            "download VM workspace failed: {error}"
        )));
    }
    let source = temp.join(cwd.file_name().unwrap_or_default());
    for relative in current.keys().filter(|p| !guest.contains_key(*p)) {
        std::fs::remove_file(cwd.join(relative)).ok();
    }
    copy_tree(&source, cwd).map_err(|e| unavailable(e.to_string()))?;
    let next = host_manifest(cwd).map_err(|e| unavailable(e.to_string()))?;
    std::fs::write(
        manifest_path(cwd),
        serde_json::to_vec_pretty(&next).unwrap(),
    )
    .map_err(|e| unavailable(e.to_string()))?;
    tokio::fs::remove_dir_all(&temp).await.ok();
    Ok(())
}

fn copy_tree(source: &Path, target: &Path) -> std::io::Result<()> {
    if source.is_dir() {
        std::fs::create_dir_all(target)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            if entry.file_name() != ".nonoclaw" {
                copy_tree(&entry.path(), &target.join(entry.file_name()))?;
            }
        }
    } else {
        std::fs::copy(source, target)?;
    }
    Ok(())
}

fn copy_tree_filtered(source: &Path, target: &Path) -> std::io::Result<()> {
    if source.is_dir() {
        std::fs::create_dir_all(target)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            if is_sync_excluded(&entry.file_name()) {
                continue;
            }
            copy_tree_filtered(&entry.path(), &target.join(entry.file_name()))?;
        }
    } else {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(source, target)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_guest_paths_are_project_relative_for_display() {
        let cwd = Path::new("/tmp/todolist");
        assert_eq!(
            display_guest_path(cwd, "/workspace/todolist/src/App.tsx", true),
            "src/App.tsx"
        );
        assert_eq!(
            display_guest_search_output(
                cwd,
                "/workspace/todolist/src/App.tsx:12:const app = true\n",
                true,
            ),
            "src/App.tsx:12:const app = true"
        );
    }

    #[test]
    fn legacy_isolated_project_prefix_is_removed_when_host_path_is_missing() {
        let cwd = Path::new("/definitely-missing/todolist");
        assert_eq!(
            host_path_for_input(cwd, "todolist/src/App.tsx", true),
            cwd.join("src/App.tsx")
        );
    }

    #[test]
    fn sync_excludes_reproducible_and_private_directories() {
        for name in [
            ".nonoclaw",
            "node_modules",
            "target",
            ".cache",
            "coverage",
            ".next",
        ] {
            assert!(is_sync_excluded(std::ffi::OsStr::new(name)));
        }
        assert!(!is_sync_excluded(std::ffi::OsStr::new("src")));
    }
}
