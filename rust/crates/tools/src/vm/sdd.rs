//! Specs live alongside the code. A short-lived file transaction holds the
//! project lock across read, Rust transition, and atomic file replacement.
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Action {
    Status,
    Init {
        version: String,
    },
    Free {
        version: String,
    },
    New {
        version: String,
        title: String,
        #[serde(default)]
        text: String,
    },
    Select {
        version: String,
        id: String,
    },
    Save {
        version: String,
        id: String,
        doc: Doc,
        text: String,
    },
    Approve {
        version: String,
        id: String,
    },
    Rework {
        version: String,
        id: String,
    },
    Advance {
        text: Option<String>,
        version: String,
        id: String,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Doc {
    Spec,
    Design,
    Tasks,
    Acceptance,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Draft,
    Approved,
    Designed,
    Planned,
    Implementing,
    Verifying,
    Reviewing,
    Completed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub stage: Stage,
    #[serde(default, skip_serializing)]
    pub done: usize,
    #[serde(default, skip_serializing)]
    pub total: usize,
    #[serde(default)]
    approved_spec: String,
    #[serde(default)]
    approved_design: String,
    #[serde(default)]
    approved_plan: String,
    #[serde(default)]
    verified: String,
    #[serde(default)]
    archived: String,
}

type Docs = BTreeMap<Doc, String>;

#[derive(Debug, Clone, Serialize)]
pub struct View {
    pub enabled: bool,
    pub version: String,
    pub active: String,
    pub items: Vec<Summary>,
    pub docs: Docs,
    pub criteria: Vec<Criterion>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub id: String,
    pub title: String,
    pub stage: Stage,
    pub done: usize,
    pub total: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    format: u8,
    enabled: bool,
    active: String,
    items: Vec<Item>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Snapshot {
    state: Option<State>,
    docs: BTreeMap<String, Docs>,
}

fn digest(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

impl Snapshot {
    fn version(&self) -> Result<String> {
        Ok(digest(serde_json::to_vec(self)?))
    }
    fn view(&self) -> Result<View> {
        let state = self.state.as_ref();
        let active = state.map(|s| s.active.clone()).unwrap_or_default();
        let items = state
            .into_iter()
            .flat_map(|s| &s.items)
            .map(|item| Summary {
                id: item.id.clone(),
                title: item.title.clone(),
                stage: item.stage,
                done: item.done,
                total: item.total,
            })
            .collect();
        let docs = self.docs.get(&active).cloned().unwrap_or_else(empty_docs);
        Ok(View {
            enabled: state.is_some_and(|s| s.enabled),
            version: self.version()?,
            criteria: criteria(&docs),
            docs,
            active,
            items,
        })
    }

    fn transition(&mut self, action: Action) -> Result<serde_json::Value> {
        let version = match &action {
            Action::Status => unreachable!(),
            Action::Init { version }
            | Action::Free { version }
            | Action::New { version, .. }
            | Action::Select { version, .. }
            | Action::Save { version, .. }
            | Action::Approve { version, .. }
            | Action::Rework { version, .. }
            | Action::Advance { version, .. } => version,
        };
        ensure!(
            *version == self.version()?,
            "需求已变化，请刷新并核对后重试"
        );
        let init = matches!(action, Action::Init { .. });
        let new = matches!(action, Action::New { .. });
        let state = self.state.get_or_insert_with(|| State {
            format: 1,
            ..State::default()
        });
        ensure!(state.enabled || init, "请先启用 SDD");
        let mut files = Docs::new();
        match action {
            Action::Init { .. } => state.enabled = true,
            Action::Free { .. } => state.enabled = false,
            Action::Select { id, .. } => {
                ensure!(self.docs.contains_key(&id), "找不到需求");
                state.active = id;
            }
            Action::New { title, text, .. } => {
                let title = title.trim();
                ensure!(
                    !title.is_empty()
                        && title.chars().count() <= 120
                        && !title.chars().any(char::is_control),
                    "需求标题应为 1 至 120 个字符"
                );
                let next = self
                    .docs
                    .last_key_value()
                    .map(|(id, _)| id[1..].parse::<u32>())
                    .transpose()?
                    .unwrap_or_default()
                    + 1;
                ensure!(next <= 999, "需求编号已用完");
                let id = format!("F{next:03}");
                files = empty_docs();
                files.insert(Doc::Spec, text);
                self.docs.insert(id.clone(), files.clone());
                state.active = id.clone();
                state.items.push(Item {
                    id,
                    title: title.into(),
                    stage: Stage::Draft,
                    approved_spec: String::new(),
                    approved_design: String::new(),
                    approved_plan: String::new(),
                    verified: String::new(),
                    archived: String::new(),
                    done: 0,
                    total: 0,
                });
            }
            Action::Save { ref id, .. }
            | Action::Approve { ref id, .. }
            | Action::Rework { ref id, .. }
            | Action::Advance { ref id, .. } => {
                ensure!(*id == state.active, "当前需求已切换");
                let item = state
                    .items
                    .iter_mut()
                    .find(|i| &i.id == id)
                    .context("找不到需求")?;
                let docs = self.docs.get_mut(id).context("未找到需求文件")?;
                match action {
                    Action::Save { doc, text, .. } => {
                        files.insert(doc, text.clone());
                        docs.insert(doc, text);
                        item.refresh(docs);
                    }
                    Action::Approve { .. } => {
                        ensure!(
                            item.stage == Stage::Draft && !docs[&Doc::Spec].trim().is_empty(),
                            "请先填写并保存需求规格"
                        );
                        item.approved_spec = digest(&docs[&Doc::Spec]);
                        item.stage = Stage::Approved;
                    }
                    Action::Rework { .. } => {
                        ensure!(
                            matches!(
                                item.stage,
                                Stage::Verifying | Stage::Reviewing | Stage::Completed
                            ),
                            "当前阶段无法返回实施"
                        );
                        item.stage = Stage::Implementing;
                    }
                    Action::Advance { text, .. } => {
                        use Stage::*;
                        item.stage = match item.stage {
                            Draft => bail!("请先确认需求规格"),
                            Approved => {
                                ensure!(
                                    !docs[&Doc::Design].trim().is_empty(),
                                    "请先填写并保存技术设计"
                                );
                                item.approved_design = digest(&docs[&Doc::Design]);
                                Designed
                            }
                            Designed => {
                                ensure!(item.total > 0, "请添加任务，例如 - [ ] 编写测试");
                                item.approved_plan = plan_digest(&docs[&Doc::Tasks]);
                                Planned
                            }
                            Planned => Implementing,
                            Implementing => {
                                ensure!(
                                    item.total > 0 && item.done == item.total,
                                    "请先完成全部任务"
                                );
                                append_record(docs, &mut files, "## SDD 验收 · 待执行");
                                Verifying
                            }
                            Verifying => {
                                let record = &docs[&Doc::Acceptance];
                                ensure!(
                                    passed(verification(record), "验收"),
                                    "请运行自动验收，或填写「## SDD 验收 · 通过」及测试证据"
                                );
                                for ac in criteria(docs) {
                                    ensure!(ac.passed, "请补充 {}: PASS 以及实际验证证据", ac.id);
                                }
                                item.verified = digest(verification(record).trim_end());
                                append_record(docs, &mut files, "## SDD 审查 · 待执行");
                                Reviewing
                            }
                            Reviewing => {
                                let record = &docs[&Doc::Acceptance];
                                ensure!(
                                    item.verified == digest(verification(record).trim_end())
                                        && passed(
                                            record
                                                .rsplit_once("## SDD 验收 · ")
                                                .map(|(_, tail)| tail)
                                                .unwrap_or(""),
                                            "审查"
                                        ),
                                    "请运行自动审查，或填写「## SDD 审查 · 通过」及审查结论"
                                );
                                if let Some(text) = text.filter(|s| !s.trim().is_empty()) {
                                    ensure!(!text.contains("## SDD "), "Git 记录格式异常");
                                    append_record(docs, &mut files, &text);
                                }
                                item.archived = digest(&docs[&Doc::Acceptance]);
                                Completed
                            }
                            Completed => bail!("需求已完成"),
                        }
                    }
                    _ => unreachable!(),
                }
            }
            Action::Status => unreachable!(),
        }
        ensure!(
            files
                .values()
                .all(|t| t.len() <= 128 * 1024 && !t.contains('\0')),
            "文档不可包含空字符或超过 128 KiB"
        );
        ensure!(
            self.docs
                .values()
                .flat_map(|d| d.values())
                .map(String::len)
                .sum::<usize>()
                <= 4 * 1024 * 1024,
            "规格总量超出 4 MiB"
        );
        ensure!(
            serde_json::to_vec_pretty(&state)?.len() < 256 * 1024,
            "规格索引已满"
        );
        Ok(serde_json::json!({"init":init,"new":new,"state":state,"files":files}))
    }
}

fn append_record(docs: &mut Docs, files: &mut Docs, text: &str) {
    let record = docs.get_mut(&Doc::Acceptance).unwrap();
    if !record.is_empty() {
        record.push_str("\n\n");
    }
    record.push_str(text);
    record.push('\n');
    files.insert(Doc::Acceptance, record.clone());
}

// Only the current verification round can qualify for review.
fn verification(record: &str) -> &str {
    let latest = record
        .rfind("## SDD 验收 · ")
        .map(|i| &record[i..])
        .unwrap_or("");
    latest.split("## SDD 审查 · ").next().unwrap_or("")
}

fn passed(record: &str, phase: &str) -> bool {
    let latest = record
        .rsplit_once(&format!("## SDD {phase} · "))
        .map(|(_, r)| r)
        .unwrap_or("");
    latest.split_once('\n').is_some_and(|(status, body)| {
        status.trim() == "通过"
            && !body.trim().is_empty()
            && !body.lines().any(|l| l.trim() == "SDD_FAIL")
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct Criterion {
    id: String,
    text: String,
    passed: bool,
}

fn criteria(docs: &Docs) -> Vec<Criterion> {
    static AC: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let ac = AC.get_or_init(|| {
        regex::Regex::new(r"(?i)^\s*(?:[-*+]\s+)?AC-?([0-9]+)\s*[:：]\s*(\S.*)$").unwrap()
    });
    let mut results = BTreeMap::new();
    for row in verification(&docs[&Doc::Acceptance])
        .lines()
        .filter_map(|l| ac.captures(l))
    {
        let mut words = row[2].split_whitespace();
        let ok = words.next() == Some("PASS") && words.next().is_some();
        results
            .entry(row[1].to_owned())
            .and_modify(|v| *v = false)
            .or_insert(ok);
    }
    docs[&Doc::Spec]
        .lines()
        .filter_map(|l| ac.captures(l))
        .map(|row| Criterion {
            id: format!("AC{}", &row[1]),
            text: row[2].to_owned(),
            passed: results.get(&row[1]) == Some(&true),
        })
        .collect()
}

fn empty_docs() -> Docs {
    [Doc::Spec, Doc::Design, Doc::Tasks, Doc::Acceptance]
        .into_iter()
        .map(|d| (d, String::new()))
        .collect()
}

// Checking off an agreed task changes progress, not the approved plan.
fn plan_digest(tasks: &str) -> String {
    static MARKER: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let marker =
        MARKER.get_or_init(|| regex::Regex::new(r"(?m)^([ \t]*[-*+][ \t]+)\[[xX]\]").unwrap());
    digest(marker.replace_all(tasks, "${1}[ ]").as_bytes())
}

impl Item {
    fn refresh(&mut self, docs: &Docs) {
        use Stage::*;
        static TASK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let task = TASK.get_or_init(|| regex::Regex::new(r"^\s*[-*+]\s+\[([ xX])\]\s+\S").unwrap());
        self.done = 0;
        self.total = 0;
        for row in docs[&Doc::Tasks].lines().filter_map(|l| task.captures(l)) {
            self.total += 1;
            if &row[1] != " " {
                self.done += 1;
            }
        }
        // A direct edit by the VM agent must invalidate stale progress too.
        if self.approved_spec != digest(&docs[&Doc::Spec]) {
            self.stage = Draft;
            self.approved_spec.clear();
        } else if self.approved_design != digest(&docs[&Doc::Design]) {
            self.stage = self.stage.min(Approved);
        } else if self.total == 0 || self.approved_plan != plan_digest(&docs[&Doc::Tasks]) {
            self.stage = self.stage.min(Designed);
        } else if self.done < self.total {
            self.stage = self.stage.min(Implementing);
        } else if self.stage >= Reviewing
            && self.verified != digest(verification(&docs[&Doc::Acceptance]).trim_end())
        {
            self.stage = Verifying;
        } else if self.stage == Completed
            && !self.archived.is_empty()
            && self.archived != digest(&docs[&Doc::Acceptance])
        {
            self.stage = self.stage.min(Reviewing);
        }
    }
}

pub async fn apply(cwd: &Path, action: Action) -> Result<View> {
    super::project::validate_project_dir(cwd)?;
    let script = include_str!("sdd.py");
    let _guard;
    let mut command;
    if super::project::is_native(cwd) {
        let (instance, guard) = super::workspace::prepare(cwd, "default", true).await?;
        _guard = guard;
        command = Command::new("ssh");
        command
            .args(super::ssh::base_ssh_args(cwd, &instance))
            .arg(format!(
                "python3 -I -c '{}' '{}'",
                script.replace('\'', "'\\''"),
                super::workspace::workspace_root(cwd)
            ));
    } else {
        command = Command::new("python3");
        command.args(["-I", "-c", script]).arg(cwd.canonicalize()?);
    }
    tokio::time::timeout(Duration::from_secs(30), transaction(command, action))
        .await
        .context("读取或写入 SDD 文件超时")?
}

async fn transaction(mut cmd: Command, action: Action) -> Result<View> {
    let mut process = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("无法启动 SDD 文件服务，请检查 Python 3 和工作区")?;
    let mut output = BufReader::new(process.stdout.take().unwrap()).lines();
    let mut input = process.stdin.take().unwrap();
    let read = |line: Option<String>| -> Result<serde_json::Value> {
        let value: serde_json::Value = serde_json::from_str(&line.context("无法访问 SDD 工作区")?)?;
        if let Some(e) = value["error"].as_str() {
            bail!("{e}")
        }
        Ok(value)
    };
    let mut snapshot: Snapshot = serde_json::from_value(read(output.next_line().await?)?)?;
    if let Some(state) = &mut snapshot.state {
        ensure!(
            state.items.is_empty() && state.active.is_empty()
                || snapshot.docs.contains_key(&state.active),
            "当前需求编号无效"
        );
        for item in &mut state.items {
            item.refresh(snapshot.docs.get(&item.id).context("需求文档缺失")?);
        }
    }
    if !matches!(action, Action::Status) {
        let mut data = serde_json::to_vec(&snapshot.transition(action)?)?;
        data.push(b'\n');
        input.write_all(&data).await?;
        ensure!(
            read(output.next_line().await?)?["ok"] == true,
            "规格保存失败"
        );
    }
    drop(input);
    ensure!(process.wait().await?.success(), "SDD 文件服务异常");
    snapshot.view()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::symlink};

    async fn change(cwd: &Path, v: &View, mut action: serde_json::Value) -> Result<View> {
        action["version"] = json!(v.version);
        action["id"] = json!(v.active);
        apply(cwd, serde_json::from_value(action)?).await
    }

    #[tokio::test]
    async fn workflow_resume_and_external_change() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let v = apply(cwd, Action::Status).await.unwrap();
        assert!(!v.enabled && !cwd.join("specs").exists());
        let v = change(cwd, &v, json!({"kind":"init"})).await.unwrap();
        let mut v = change(
            cwd,
            &v,
            json!({"kind":"new","title":"全文搜索","text":"支持中文"}),
        )
        .await
        .unwrap();
        assert_eq!(v.active, "F001");
        assert!(change(cwd, &v, json!({"kind":"advance"})).await.is_err());
        v = change(cwd, &v, json!({"kind":"approve"})).await.unwrap();
        assert!(change(cwd, &v, json!({"kind":"advance"})).await.is_err());
        for action in [
            json!({"kind":"save","doc":"design","text":"扫描标题"}),
            json!({"kind":"advance"}),
            json!({"kind":"save","doc":"tasks","text":"- [x] 后端\n- [ ] 前端"}),
            json!({"kind":"advance"}),
            json!({"kind":"advance"}),
        ] {
            v = change(cwd, &v, action).await.unwrap();
        }
        assert_eq!(v.items[0].stage, Stage::Implementing);
        assert_eq!((v.items[0].done, v.items[0].total), (1, 2));
        assert!(change(cwd, &v, json!({"kind":"advance"})).await.is_err());
        let pending = v.version.clone();
        v = change(cwd, &v, json!({"kind":"free"})).await.unwrap();
        assert!(!v.enabled);
        v = change(cwd, &v, json!({"kind":"init"})).await.unwrap();
        assert_eq!(v.version, pending);
        fs::write(cwd.join("specs/F001/tasks.md"), "- [x] 后端\n- [x] 前端").unwrap();
        assert!(
            change(cwd, &v, json!({"kind":"save","doc":"tasks","text":"oops"}))
                .await
                .is_err()
        );
        v = apply(cwd, Action::Status).await.unwrap();
        v = change(cwd, &v, json!({"kind":"advance"})).await.unwrap();
        assert!(change(cwd, &v, json!({"kind":"advance"})).await.is_err());
        v = change(
            cwd,
            &v,
            json!({"kind":"save","doc":"acceptance","text":"## SDD 验收 · 通过\n测试通过"}),
        )
        .await
        .unwrap();
        v = change(cwd, &v, json!({"kind":"advance"})).await.unwrap();
        assert!(change(cwd, &v, json!({"kind":"advance"})).await.is_err());
        v = change(
            cwd,
            &v,
            json!({"kind":"save","doc":"acceptance","text":"## SDD 验收 · 通过\n测试通过\n## SDD 审查 · 通过\n无遗漏"}),
        )
        .await
        .unwrap();
        v = change(cwd, &v, json!({"kind":"advance"})).await.unwrap();
        assert_eq!(v.items[0].stage, Stage::Completed);
        let path = cwd.join("specs/F001/acceptance.md");
        fs::write(
            &path,
            v.docs[&Doc::Acceptance].replace("测试通过", "新证据"),
        )
        .unwrap();
        assert_eq!(
            apply(cwd, Action::Status).await.unwrap().items[0].stage,
            Stage::Verifying
        );
        fs::write(&path, &v.docs[&Doc::Acceptance]).unwrap();
        v = change(cwd, &v, json!({"kind":"rework"})).await.unwrap();
        v = change(cwd, &v, json!({"kind":"advance"})).await.unwrap();
        assert!(change(cwd, &v, json!({"kind":"advance"})).await.is_err());
        fs::write(cwd.join("specs/F001/tasks.md"), "- [x] 变更任务").unwrap();
        let changed = apply(cwd, Action::Status).await.unwrap();
        assert_eq!(changed.items[0].stage, Stage::Designed);
        fs::write(cwd.join("specs/F001/design.md"), "改用索引").unwrap();
        let changed = apply(cwd, Action::Status).await.unwrap();
        assert_eq!(changed.items[0].stage, Stage::Approved);
        fs::write(cwd.join("specs/F001/spec.md"), "新增拼音搜索").unwrap();
        let fresh = apply(cwd, Action::Status).await.unwrap();
        assert_eq!(fresh.items[0].stage, Stage::Draft);
        assert_ne!(fresh.version, v.version);
    }

    #[test]
    fn evidence_is_per_criterion_and_round() {
        let mut docs = empty_docs();
        docs.insert(Doc::Spec, "- AC-1：中文\nAC2: search".into());
        docs.insert(Doc::Acceptance,"## SDD 验收 · 通过\nAC2: PASS obsolete\n## SDD 验收 · 通过\nAC1: PASS 中文测试\nAC2: FAIL missing".into());
        let rows = criteria(&docs);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].passed && !rows[1].passed);
        assert!(!passed(
            "## SDD 验收 · 通过\nok\n## SDD 验收 · 未通过\nfailed",
            "验收"
        ));
    }

    #[tokio::test]
    async fn unrelated_specs_and_symlinks_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        fs::create_dir_all(cwd.join("specs/F001")).unwrap();
        fs::write(cwd.join("specs/architecture.md"), "existing").unwrap();
        let v = apply(cwd, Action::Status).await.unwrap();
        let v = change(cwd, &v, json!({"kind":"init"})).await.unwrap();
        assert_eq!(
            fs::read_to_string(cwd.join("specs/architecture.md")).unwrap(),
            "existing"
        );
        assert!(
            change(cwd, &v, json!({"kind":"new","title":"will collide"}))
                .await
                .is_err()
        );
        fs::remove_dir(cwd.join("specs/F001")).unwrap();
        let v = change(cwd, &v, json!({"kind":"new","title":"first"}))
            .await
            .unwrap();
        fs::remove_file(cwd.join("specs/F001/tasks.md")).unwrap();
        symlink("../architecture.md", cwd.join("specs/F001/tasks.md")).unwrap();
        assert!(change(
            cwd,
            &v,
            json!({"kind":"save","doc":"tasks","text":"overwrite"})
        )
        .await
        .is_err());
        assert_eq!(
            fs::read_to_string(cwd.join("specs/architecture.md")).unwrap(),
            "existing"
        );
    }
}
