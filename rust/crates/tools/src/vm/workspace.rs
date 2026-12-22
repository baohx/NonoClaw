//! Structured file operations executed inside the selected VM workspace.
use crate::vm::{backend::load_vm_settings, ready_instance, ssh};
use nonoclaw_core::{Error, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

// The desktop watcher and tools share a single per-instance baseline.
// Hold through execution and sync-out, not just the upload.
pub(super) static TRANSFER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// Keep the guard in the caller through the operation and any write-back.
pub(super) async fn prepare(
    cwd: &Path,
    name: &str,
    isolated: bool,
) -> Result<(
    super::VmInstance,
    Option<tokio::sync::MutexGuard<'static, ()>>,
)> {
    let guard = if isolated {
        Some(TRANSFER.lock().await)
    } else {
        None
    };
    let inst = ready_instance(cwd, name).await.map_err(unavailable)?;
    if isolated {
        super::sync::reconcile(cwd, &inst).await?;
    }
    Ok((inst, guard))
}

const WORKSPACE: &str = "/workspace";

// Isolated VMs need the source tree and user-authored assets. Dependency
// installs, compiler outputs, caches, and NonoClaw's own state are either
// reproducible or private to the host. Copying them made small projects fill
// an 8 GiB guest disk before the agent could start working.
pub(super) const SYNC_EXCLUDED_DIRS: &[&str] = &[
    ".git",
    "release",
    ".nonoclaw",
    "node_modules",
    "target",
    ".cache",
    "coverage",
    ".next",
    ".code-review-graph",
];

pub(super) fn is_sync_excluded(name: &std::ffi::OsStr) -> bool {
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
def publish(p,data):
 if 'root' in q:
  mode=os.stat(p,follow_symlinks=False).st_mode if os.path.exists(p) else 0o644
  request(dict(op='apply',root=q['root'],exclude=q['exclude'],path=q['relative'],
               expected=q['expected_hash'],data=base64.b64encode(data).decode(),mode=mode))
 else:
  os.makedirs(os.path.dirname(p),exist_ok=True)
  tmp=p+'.nonoclaw-tmp'; open(tmp,'wb').write(data); os.replace(tmp,p)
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
  data=bytes.fromhex(q.get('content',''))
  try: publish(p,data)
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
   out=result.encode(); publish(p,out)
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
    if !settings.vm_mode() {
        return Ok(None);
    }
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let mut request = request;
    request["version"] = Value::from(1);
    let root = workspace_root(cwd);
    let relative = request["path"]
        .as_str()
        .and_then(|path| path.strip_prefix(&format!("{root}/")))
        .unwrap_or("")
        .to_owned();
    let write =
        isolated(&settings) && matches!(request["op"].as_str(), Some("write") | Some("edit"));
    if write
        && (relative.is_empty()
            || relative.split('/').any(|p| is_sync_excluded(p.as_ref()))
            || crate::sensitive::is_sensitive_path(&cwd.join(&relative)))
    {
        return Err(unavailable("file excluded from isolated workspace sync"));
    }
    let (inst, _transfer) = prepare(cwd, "default", isolated(&settings)).await?;
    if write {
        request["root"] = Value::String(root);
        request["relative"] = Value::String(relative.clone());
        request["exclude"] = serde_json::json!(SYNC_EXCLUDED_DIRS);
        let expected = super::sync::expected(cwd, &inst, &relative)?;
        if !request["expected_hash"].is_null() && request["expected_hash"] != expected {
            return Err(unavailable("file changed since read"));
        }
        request["expected_hash"] = expected;
    }
    let encoded = serde_json::to_vec(&request)
        .map_err(|e| Error::Tool {
            tool: "VmWorkspace".into(),
            message: e.to_string(),
        })?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let script = if request["root"].is_string() {
        let helper = include_str!("sync_guest.py")
            .split_once("if __name__ ==")
            .unwrap()
            .0;
        format!("{helper}\n{PY}")
    } else {
        PY.to_owned()
    };
    let command = format!(
        "python3 -I -c {} {}",
        shell_quote(&script),
        shell_quote(&encoded)
    );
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
    if write {
        super::sync::reconcile(cwd, &inst).await?;
        if value["ok"] == true && value["hash"] != super::sync::expected(cwd, &inst, &relative)? {
            return Err(unavailable(
                "Concurrent host save took precedence. Re-read the file before editing again.",
            ));
        }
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
