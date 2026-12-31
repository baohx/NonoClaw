# NonoClaw

**Rust coding agent · Web and Electron desktop · v1.0.0**

NonoClaw runs coding tasks with configurable models, project files, Git, memory, and a persistent Linux VM. The Web and desktop clients share the Rust backend. The desktop app keeps the chat page focused and puts execution traces, settings, and the VM screen in menus.

![NonoClaw full interface with labeled areas](docs/assets/interface-annotated.png)

The screenshot shows a local demo session with no conversations. It marks project navigation, the top bar, conversation area, Insight, composer, and More menu.

![NonoClaw overview](docs/assets/overview.svg)

[中文说明](#中文说明) · [Install](#install) · [Configure](#configure) · [VM and project data](#vm-and-project-data) · [CLI](#cli) · [Build and verify](#build-and-verify)

## What is available

- **Coding tools.** Read, Write, Edit, Glob, Grep, Bash, web tools, task tools, subagents, and MCP tools. The built-in registry is in [`rust/crates/tools/src/builtin/mod.rs`](rust/crates/tools/src/builtin/mod.rs).
- **Model configuration.** Multiple model profiles, per-model limits, and optional document and video models. Configure these in `settings.json` or the desktop settings window.
- **Sessions and memory.** Project-scoped conversations, facts and task memory, session search, and a global wiki knowledge base.
- **Interfaces.** Local Web UI, Electron desktop, mobile access through an authenticated QR URL, a VM screen viewer, and a headless CLI. The top-right More menu shows the app version.
- **Spec-driven development (SDD).** Choose SDD when creating a project or open **需求与开发** in the local Web or desktop sidebar. Approve specs, track Markdown tasks, and resume with `/sdd resume`. Free development remains the default. [Workflow and commands](#sdd-规格驱动开发).
- **Execution choices.** New projects default to a VM-native worktree. Hybrid projects synchronize files with the host. Local projects use host tools. Linux uses QEMU + KVM by default, with Firecracker available as an alternative.

## Install

Linux is the primary desktop build target. The installer requires Rust, Node.js 22.12 or newer, npm, and the tools checked by [`rust/install.sh`](rust/install.sh). VM image creation also requires Docker. QEMU execution on Linux requires `qemu-system-x86_64` and access to `/dev/kvm`.

```bash
cd rust
bash install.sh
```

The default install builds the CLI, Web assets, and Linux Electron desktop shell. `bash install.sh --no-electron` builds only the CLI and Web app. `--release` selects the slower full-LTO build. `--verbose` streams build logs. Run `bash install.sh --help` for the full option list. The installer can request `sudo` to configure Chromium's sandbox helper when needed.

The CLI normally lands at `~/.local/bin/nonoclaw`, and Web assets under `${XDG_DATA_HOME:-$HOME/.local/share}/nonoclaw/frontend/dist`. Add `~/.local/bin` to `PATH` if your shell does not already include it. `NONOCLAW_BIN_DIR` and `NONOCLAW_DATA_DIR` customize install destinations. Runtime settings and sessions use `NONOCLAW_HOME` or `~/.nonoclaw`, which is a separate directory.

Windows has a separate installer at [`rust/install.ps1`](rust/install.ps1). It builds the CLI and Web frontend. The Linux VM backend is unavailable on native Windows, so choose host execution or run NonoClaw in a Linux environment.

## Start

```bash
nonoclaw --version
nonoclaw --serve-http 127.0.0.1:8765
nonoclaw -p "Explain this repository"
```

The loopback Web server serves the local UI. For access from another device, configure a reachable listener and `--public-url`, or use `--tunnel`. Remote clients use the authenticated URL supplied by the app. Avoid sharing the QR token. `nonoclaw --help` lists the current flags.

The Electron launcher is installed as `~/.local/bin/nonoclaw-desktop` when the desktop build and Chromium sandbox setup succeed. The desktop window has a light/dark toggle. More contains execution traces, API logs, VM Screen Viewer, video studio, and the app version. Settings and the knowledge base are available from the desktop menu.

**Mobile access in Electron** requires `cloudflared` on your PATH. Choose **更多 → 手机访问** to open a temporary public Cloudflare Tunnel. Scan the QR code once NonoClaw verifies the public WebSocket. Anyone with the link has access, so keep it private. **收起** keeps the tunnel open. **重新连接** replaces the link. To end access, select **关闭隧道** or quit Electron.

Web chat tasks and queued prompts continue while the backend is running, even with every tab closed. Reopen the same session to follow progress, answer a question, or cancel. On Linux, closing the desktop window during a task offers background execution. Launch NonoClaw again to restore the window. Fully quitting stops work and syncs VM files. Powering off the backend machine interrupts active tasks.

## Configure

Create `~/.nonoclaw/settings.json` or use the desktop settings window. For example, replace the placeholder endpoint and key with values for your provider.

```json
{
  "models": [
    {
      "name": "my-model",
      "baseUrl": "https://provider.example/api/anthropic",
      "apiKey": "YOUR_API_KEY",
      "default": true
    }
  ],
  "vm": {
    "defaultExecution": "vm",
    "backend": "qemu",
    "workspaceMode": "isolated"
  }
}
```

User settings live in `~/.nonoclaw/settings.json`. Project settings live in `.nonoclaw/settings.json`, and local project overrides in `.nonoclaw/settings.local.json`. `--settings PATH` supplies an explicit file. The actual field definitions and merge rules are in [`rust/crates/engine/src/settings.rs`](rust/crates/engine/src/settings.rs). Keep credentials out of committed project files.

Existing directories without a project mode inherit the global execution and workspace defaults. A mode chosen at creation takes priority over those defaults. `vm.defaultExecution` accepts `vm` or `host`. `vm.backend` accepts `qemu` or `firecracker`. QEMU uses an isolated workspace automatically. Set `vm.workspaceMode` to `isolated` when using Firecracker if you want the same synchronization policy. Auto-compaction now derives its threshold from the selected model's context window, subtracting the model's maximum output and a 2,048-token safety margin. The 150,000-token value is only a fallback when the provider does not declare a context window. Set `compactThreshold` only when you intentionally want an earlier limit.

### Lean coding profile

[Ultra and Lean benchmark](scripts/profile_benchmark/README.md)

Lean is the default with standard budgets. An explicit `promptProfile` takes priority. For the Ultra preset, set `tokenMode` to `ultra` and remove `promptProfile`. To use Full, select `full` with standard budgets. Restart NonoClaw after saving.

Lean starts with ToolSearch, Read, Edit, Bash, Grep and Glob. Lean ignores the legacy `autoSelectMcpTopK` setting. Set `toolAutoSelectTopK` explicitly to enable intent selection. By default it skips automatic tool selection from past prompts. ToolSearch can activate additional schemas on the next request, so tasks that need many integrations may take more turns. Explicit core tools, selection limits, MCP policies and skill disclosure still apply. VM mode keeps its browser and desktop tools. This profile leaves permissions, model limits and compaction thresholds unchanged.

To compare prompt and tool sizes locally, run `cd rust && cargo test -p nonoclaw-engine lean_payload -- --nocapture`. The fixture counts system text and tool JSON with the GPT-4o tokenizer. For a real comparison, repeat the same task with the same model and fresh sessions. Check the result, total billed tokens, cache hits, turns and elapsed time.

## VM and project data

Select the project at the bottom of the sidebar and choose **New project** (新建项目). Use a local browser or Electron. Adding an existing directory preserves its current settings.

| Mode | Files and Git | When to use it |
| --- | --- | --- |
| VM-native (default) | One working tree and repository on the VM disk | Start empty or clone a GitHub HTTPS or SSH URL. Leave the branch blank for the default. |
| Hybrid | Host files synchronized with an isolated guest. Git runs in the VM. | Keep editing with a host IDE. |
| Local | Files, commands and Git run on the host | Work without a VM. |

VM-native mode checks out the repository inside the guest. The Git panel checks GitHub for updates and supports fast-forward and undo. Migrated projects can explicitly import host commits and working changes after preview. It skips host alignment, dependency synchronization and file mirroring. Click a file to open it in the VM desktop terminal editor. Removing a project from the list preserves its disk. To restore the entry, add the existing `~/.nonoclaw/native-workspaces/<name>` directory. Back up the stopped VM before deleting any private data. Push commits regularly to preserve them outside the VM.

In native mode the agent uses Bash in `/workspace/<project>` and reads project rules from the VM. Browser screenshots go to private temporary files in the guest. Host file transfers, VM lifecycle controls, duplicate shells, host stdio MCP and loopback MCP endpoints are hidden from the agent. Use the project panel for VM management.

In VM mode, selecting a project starts its default VM. Switching projects or exiting the backend stops the previous guest while retaining its disk. Native instances live in `~/.nonoclaw/native-vms/<name>/default/`. Hybrid instances remain in `~/.nonoclaw/projects/<project-key>/vm/default/`. The VM Screen Viewer shows the guest desktop, including browser, terminal, and file manager when those apps are open. Browser and desktop tools can operate in that guest.

![Hybrid workspace synchronization](docs/assets/vm-workspace.svg)

In hybrid mode, the project is copied to `/workspace/<project-name>` in the guest. File and command tools synchronize before use, and desktop changes are synchronized back. When both sides changed the same file, the host copy wins after available versions are saved in the instance's `conflicts/` directory. `.git`, `.nonoclaw`, `node_modules`, `target`, `release`, `.cache`, `coverage`, and `.next` are excluded. Guest-only files can sync back. Check the viewer or conflicts list when a transfer fails.

To keep Git access available while your laptop is off, run the backend and guest on an always-on Linux server with [GitHub App authentication](CLOUD-GITHUB.md).

On Linux and macOS, isolated VMs can reuse the host’s GitHub CLI login. Run `gh auth login` once on the host. Git runs inside the VM, with read access to the bound repository. Confirm pushes and PR changes in the local Git pane. No host private key or token is copied into the guest.

In VM mode, the Git pane, commit patches and agent summaries query the active project's guest workspace. They never fall back to host Git. An unavailable guest, a missing repository and a branch with no commits have distinct states. Open Files & Git or refresh after a terminal commit. On a local client, use the VM Git manager to stage files, commit and push the confirmed SHA to the same branch on origin. The branch menu can fetch origin, create and switch branches, fast-forward and merge after a clean-worktree check. Preview imports and diffs, stage or restore individual hunks, stash work, or resolve merge and rebase conflicts in a separate worktree. The manager also supports GitHub pull requests, operation history and VM-only worktrees with submodules. See [VM Git](VM-GIT.md). Hybrid mode also supports GitHub and bundle history import. Import keeps the current files and never replaces an existing repository. Only explicit host mode runs Git on the host for these queries.

The VM image builder is [`scripts/vm/build-image.sh`](scripts/vm/build-image.sh). It expects a Debian 12 nocloud image and a Firecracker ELF kernel in `release/vm/`, then writes kernels, the base ext4 disk, initrd, and SSH keys to `~/.nonoclaw/vm/`. The source file header lists asset names and overrides such as `MIRROR` and `SIZE_GB`. Building the image is separate from installing the app.

Existing Firecracker instances switch to QEMU on their next stopped start. The migration copies the cold disk and metadata into `.backend-backups/` before booting. If the destination cannot boot, NonoClaw restores the source disk and state. Switching back uses the current disk and keeps changes made after migration. Keep enough free disk space for backups. The VM disk is persistent and is not automatically pruned.

## CLI

```bash
nonoclaw --help
nonoclaw --list-sessions
nonoclaw --serve-http 127.0.0.1:8765 --no-open
nonoclaw -p --output-format json "Summarize the project"
nonoclaw --mcp-serve
nonoclaw --acp
```

`--model`, `--effort`, `--permission-mode`, `--max-turns`, `--max-budget`, `--context-window`, and `--compact-threshold` override run settings. `--resume` and `--continue` select previous sessions. See [`rust/crates/cli/src/main.rs`](rust/crates/cli/src/main.rs) for the current command definition. The Web server exposes session and run APIs, uploads, video endpoints, and the VM screen endpoint. API routes are registered in [`rust/crates/cli/src/serve_http/connection.rs`](rust/crates/cli/src/serve_http/connection.rs).

## Build and verify

```bash
cd frontend && npm ci && npm run build
cd ../rust && cargo test --locked -p nonoclaw-tools --lib
cargo build --locked -p nonoclaw
./target/debug/nonoclaw --version
```

The frontend uses Vite, React, and TypeScript. The Rust workspace contains `core`, `api`, `tools`, `engine`, and `cli`. Electron packaging is configured in [`frontend/electron-builder.yml`](frontend/electron-builder.yml). The installed version and the package version come from `rust/Cargo.toml` and `frontend/package.json` respectively.

---

## 中文说明

NonoClaw 是 Rust 编写的编程智能体，提供 CLI、Web 页面和 Electron 桌面版。它支持多模型配置、项目文件与 Git 操作、会话与知识记忆、MCP 工具，以及可持久化的 Linux 虚拟机。当前版本为 **v1.0.0**。

![NonoClaw 功能概览](docs/assets/overview.svg)

### 安装与启动

Linux 安装需要 Rust、Node.js 22.12 及以上版本和 npm。桌面版还需按安装脚本提示配置 Chromium 沙箱。构建 VM 镜像需要 Docker。在 Linux 上使用 QEMU 后端需安装 `qemu-system-x86_64` 并可访问 `/dev/kvm`。

```bash
cd rust
bash install.sh
nonoclaw --serve-http 127.0.0.1:8765
```

默认安装 CLI、Web 和 Linux 桌面版。只安装 CLI 与 Web 时使用 `bash install.sh --no-electron`。Windows 安装脚本位于 [`rust/install.ps1`](rust/install.ps1)，原生 Windows 不提供 Linux VM 后端。更多安装参数可运行 `bash install.sh --help`。

**手机访问**　确保桌面端能从 PATH 找到 `cloudflared`。点击右上角 **更多 → 手机访问**，桌面端会开启临时公网隧道。公网 WebSocket 验证通过后，用手机扫码打开当前会话。二维码和链接含访问凭证，请勿转发。**收起** 会保留连接。点击 **重新连接** 后需重新扫码。要停止分享，点击 **关闭隧道** 或完全退出桌面端。

**后台运行与重连**　网页版关闭所有标签页或临时断网后，已被后端接收的聊天任务和排队消息会继续执行。重新进入同一会话即可查看进度、处理审批或停止任务。Linux 桌面版有任务时点击关闭，可选「后台继续运行」，再次启动 NonoClaw 可恢复窗口。完全退出会停止任务、清空队列并检查 VM 文件同步。请保持运行后端的电脑开机，后端重启后无法自动续跑。

### 配置

全局配置在 `~/.nonoclaw/settings.json`，项目配置在 `.nonoclaw/settings.json`，本地覆盖在 `.nonoclaw/settings.local.json`。桌面版也提供设置界面。上文的 [JSON 示例](#configure) 展示了模型和 VM 配置。不要把 API 密钥提交到项目仓库。`NONOCLAW_HOME` 可以更改运行数据目录，`NONOCLAW_DATA_DIR` 只控制安装位置。

**默认使用六工具 Lean**（[查看实测与复测方法](scripts/profile_benchmark/README.md)）。在桌面版或网页版聊天输入框下方，点击模型旁的模式菜单即可切换 Lean、Ultra 或 Full。下一条消息生效，无需重启。已发送或排队的消息保留发送时的模式。选择按项目保存在当前客户端，不改写配置文件。选择「跟随设置」即可恢复项目或全局默认值。

要修改默认值，可在桌面版「全局设置」按下表修改并保存，完全退出后重新启动。项目配置可以覆盖全局选择。

| 方案 | 对话与模型 → 提示词方案 | 上下文与压缩 → 预算方案 |
|---|---|---|
| Lean（默认） | 未设置或 `lean` | 未设置或 `standard` |
| Ultra | 未设置 | `ultra` |
| Full | `full` | 未设置或 `standard` |

提示词方案优先于预算方案的默认值。只改提示词不会切换上下文预算。若要复现实测的 Ultra，请在「兼容设置」重置旧版 MCP 上限，在「工具与技能」重置工具筛选上限和常驻工具。

聊天框选择会同时指定提示词和预算，优先于上表中的文件设置。跟随设置时，显式 `promptProfile` 只改变提示词，缺省时由预算决定。Lean 默认不自动增加工具，Ultra 默认使用搜索发现技能。显式 `toolAutoSelectTopK`、`coreTools` 和 `skillDisclosure` 仍生效。

| 设置 | 选择顺序 |
|---|---|
| 默认对话模型 | `model` → 首个标记 `default` 的对话模型 → 首个对话模型 → 内置默认值 |
| 摘要模型 | 有效的 `compactModel` → 首个 `compact` 角色 → 当前对话模型 |
| 文档识别 | `docModel` 名称或内联配置 → 未设置时使用首个 `doc` 角色 |
| 技能索引预算 | `contextBudget.skillIndexTokens` → `skillIndexMaxTokens` → 预算方案默认值 |
| 工具筛选上限 | `toolAutoSelectTopK` → 非 Lean 模式下的旧版 `autoSelectMcpTopK` → 方案默认值 |

桌面版「兼容设置」只列出已经填写的旧字段，搜索仍可找到它们。新配置建议在模型列表中设置 `default`、`contextWindow` 和 `charsPerToken`。省略 `coreTools` 即可使用各模式的内置工具。空数组会替换内置列表。

- `models[].profile` 填不带扩展名的文件名。例如 `reviewer` 优先查找项目的 `.nonoclaw/agents/reviewer.md`，其次查找用户目录的 `~/.nonoclaw/agents/reviewer.md`。在 YAML 文件头中写入 `name: reviewer` 和 `system_prompt_append: 先列出风险及对应位置`，用单独一行的 `---` 包围文件头。权限与工具列表也可由此文件覆盖，请只使用可信配置。
- `thinking` 留空或填 `false` 表示不发送此参数。`true` 请求自适应思考，`{"type":"enabled","budget_tokens":4096}` 请求固定预算。各接口支持程度不同，混用时建议留空，按模型使用聊天框的推理强度菜单。
- `promptProfile: "minimal"` 只精简基础指令，不改变上下文预算。分区预算留空时沿用内置值，在设置页展开 `contextBudget` 可查看标准和 Ultra 的默认值。
- `skillDisclosure` 可选 `search` 按需搜索、`index` 列出名称或 `all` 加入技能说明。自动筛选 MCP 时，`mcpNoMatchPolicy: "safe"` 会在没有匹配项时展示 `mcpSafeTools` 中的完整工具名，例如 `["mcp__docs__search"]`。工具权限仍独立检查。
- 语音识别使用 `ELEVENLABS_API_KEY`，可在系统环境或「运行环境 → env」中设置。旧的顶层 `elevenlabsApiKey` 不再读取。

虚拟机默认配置由启动时的用户全局配置和显式 `--settings` 决定，后者按字段覆盖前者。项目文件和项目本地文件中的 `vm` 和 `env.NONOCLAW_VM_DIR` 配置会被忽略并提示，避免项目自行切回宿主机。新建项目时选定的工作区模式优先于全局默认值，已有目录没有单独设置时沿用原有策略。

Windows 便携包只保留密钥变量引用。打包后应在目标机器配置对应环境变量。构建脚本已移除 `--include-current-secrets`。


Lean 默认只带 ToolSearch、Read、Edit、Bash、Grep、Glob，额外工具通过 ToolSearch 激活，下一轮可用。它适合以代码阅读、修改和测试为主的任务。频繁使用多个 MCP 服务可能增加轮次。VM 图形工具、权限检查和压缩阈值保留。Lean 忽略旧版 `autoSelectMcpTopK`。要启用额外的意图筛选，请设置 `toolAutoSelectTopK`。显式设置的 `coreTools`、工具筛选上限、MCP 策略和技能披露优先。

### SDD 规格驱动开发

在本机桌面或本机网页点击左下角项目名，选择「新建项目 → VM 原生 → SDD 规格驱动」。已有项目可从左侧「需求与开发」启用。默认的「自由开发」不创建规格文件。切回自由开发会保留原有文档和进度，再次启用即可恢复。开发流程独立于 Lean、Ultra、Full。

1. 在「需求与开发」中新建需求，填写标题、范围、非目标和验收标准。保存后确认需求。
2. 保存并确认技术设计，在「开发任务」逐行写入 Markdown 清单，例如 `- [ ] 验证空搜索结果`。确认计划后点击「开始实施」。
3. 点击「执行下一项」或「连续执行」。每轮只处理一个未勾选任务，复用聊天模型、工具权限和当前 Lean、Ultra 或 Full 模式。若阶段、任务顺序或规格变化，或未按预期勾选，连续执行会停止。可以随时停止并核对已写入的文件。只想准备提示时用「继续开发」。
4. 全部勾选后点击「开始验收 → 自动验收」。建议在规格里逐行写验收标准，如 `AC1: 标题匹配忽略大小写`。Agent 会运行测试并逐条报告，面板将命令、运行编号和结论写入验收记录。测试失败或缺少证据时，修正后重新验收。点击「开始审查 → 自动审查」，核对代码、测试和规格，发现问题可「返回实施」并重新勾选需要修改的任务。
5. 在 VM 项目里从「关联 Git」进入 Git 管理，可按需求编号准备分支、提交说明和 PR 标题。暂存、提交、推送、创建 PR 和合并仍需主动操作。只有从这个入口发起的成功操作会关联到当前需求。归档前记录缓存在当前客户端，请在同一客户端核对，点击「完成需求」后关联写入 `acceptance.md`。记得将归档产生的变更也纳入版本管理。

自动验收会检查 Bash 测试命令末尾的 `&& echo SDD_TEST_OK` 和实际输出，审查需要读取代码的工具记录。两者均需模型给出逐项结论并以 `SDD_PASS` 结束。这些检查不能判断测试是否覆盖全部需求，进入下一阶段前请核对证据。人工验收可以将当轮标题改为 `## SDD 验收 · 通过`，写明测试结果，每项单独一行，如 `AC1: PASS 搜索 hi 命中 Hi`。人工审查使用 `## SDD 审查 · 通过` 并填写结论。改变规格、设计或计划内容后需要重新确认相应阶段。

| 聊天框输入 | 操作 |
| --- | --- |
| `/sdd init`、`启用 SDD` | 初始化或重新启用当前项目 |
| `/sdd new 标题`、`新建需求：标题` | 打开新建表单并填入标题 |
| `/sdd status`、`查看需求进度` | 查看当前需求和进度 |
| `/sdd resume`、`继续当前需求` | 将下一步提示填入聊天框，等待发送 |
| `/sdd clarify`、`/sdd design`、`/sdd plan` | 打开规格、设计或任务页 |
| `/sdd implement`、`/sdd verify`、`/sdd review`、`/sdd archive` | 打开任务或验收页，操作仍需在面板确认 |

项目的 `specs/` 包含 `architecture.md`、`principles.md` 和流程索引 `nonoclaw.json`。每条需求对应一个目录，如 `specs/F001/`，内含 `spec.md`、`design.md`、`tasks.md` 和 `acceptance.md`。建议将整个目录随代码提交。原生模式只在 VM 中读写，VM 不可用时停止操作。本地和混合模式使用宿主机项目目录，文件服务需要 Unix 和 Python 3。单份需求文档上限 128 KiB，需求文档合计上限 4 MiB。保存冲突时先复制未保存的文字，再撤销并刷新核对。

在有 KVM、VM 镜像、Playwright 和 Chromium 的 Linux 开发机上，构建调试版 CLI 和前端后运行 `node scripts/vm/test-sdd.cjs` 可用本地模拟模型验证全新 VM 的创建、重启恢复、连续执行、测试失败与重试、审查、本地 Git 提交、归档和自由开发切换。此脚本不会推送到 GitHub。

### 项目 VM 与同步

点击桌面版或本机网页左下角的项目名，选择 **新建项目**。已有目录继续使用「添加已有目录」，不会自动迁移。

| 模式 | 工作文件与 Git | 适用场景 |
| --- | --- | --- |
| VM 原生（默认） | 源码和 Git 仓库都在 VM 持久磁盘内 | 新建空项目，或填写 GitHub HTTPS / SSH 地址直接克隆，分支留空使用默认分支 |
| 混合 | 宿主机工作文件与 VM 同步，Git 在 VM 中执行 | 使用本机 IDE 编辑，同时让 Agent 在 VM 内工作 |
| 本地 | 文件、命令和 Git 均在宿主机 | 无需运行 VM |

**VM 原生**支持[检查远端、按需导入宿主机提交和修改、回滚](VM-GIT.md#更新与导入)。在 VM 内使用源码，不执行宿主机对齐、依赖同步或文件回传。点击文件可在 VM 桌面的终端编辑器中打开。新建原生项目默认存放在 `~/.nonoclaw/native-vms/<项目名>/default/`，请及时推送提交，并在停机后备份磁盘。从项目列表移除会保留磁盘，重新添加已有目录 `~/.nonoclaw/native-workspaces/<项目名>` 可恢复入口。

原生模式下，智能体通过 Bash 在 `/workspace/<项目名>` 执行命令，从 VM 读取项目规则。浏览器截图保存在 VM 的临时目录中。智能体的工具列表不提供跨机文件传输、VM 生命周期管理、重复的命令入口、宿主机 stdio MCP 和回环地址 MCP。需要管理 VM 时请使用项目面板。

**已有混合项目**可在本机打开左下角项目列表，点击当前项目旁的「迁移到 VM 原生」。保存文件并确认后，NonoClaw 会同步、关闭 VM 并复制系统盘，保留原项目路径、会话和原盘。请预留一份 VM 磁盘的空间。要恢复混合工作区，在同一位置选择「回滚到混合模式」。原生期间的提交和文件保留在独立归档盘中，不自动合入混合工作区。详见[迁移与回滚](VM-GIT.md#迁移与回滚)。

![混合模式的数据流](docs/assets/vm-workspace.svg)

Linux 默认后端为 QEMU + KVM。每个 VM 项目有独立磁盘，切换项目会停止前一个项目的 VM 并保留磁盘。**混合模式**下，项目文件位于 VM 的 `/workspace/<项目名>`。运行文件或命令工具前会同步，图形桌面上的改动也会回传宿主机。双端冲突时先在实例的 `conflicts/` 目录备份，再以宿主机版本为准。`.git`、依赖和构建产物等目录不参与同步。

打开混合模式项目时，NonoClaw 会按宿主机当前分支和提交对齐 VM，并在 VM 内检查 npm 和 Cargo 锁定依赖。也可以在「文件与 Git → 管理 → 与宿主机对齐」手动重试。VM 独有提交保留在备份分支，未提交的工作文件继续按上述规则同步。详见[对齐与恢复](VM-GIT.md#与宿主机对齐)。

桌面退出和切换项目会等待文件同步校验。同步失败时可重试、取消或强制操作。强制操作后，重新打开原项目时会尝试恢复，磁盘或清单损坏仍需先修复。文件同步不会提交或推送代码。

笔记本关机后仍需拉取和推送时，可在常开的 Linux 服务器上运行后端与 VM，使用 [GitHub App 短期授权](CLOUD-GITHUB.md)。

Linux 和 macOS 的隔离 VM 可复用宿主机 GitHub 登录。宿主机执行一次 `gh auth login`，新旧 VM 启动时自动为绑定仓库配置只读访问。推送和 PR 写操作由本机 Git 面板确认，宿主机私钥和令牌不会复制到 VM。

VM 模式下，Git 面板、提交补丁和 Agent 的 Git 摘要均从当前项目绑定的 VM 工作目录读取。VM 不可用、目录没有仓库、仓库尚无提交会分别显示，读取失败不会回退到宿主机。终端提交后，可重新打开“文件与 Git”或点击刷新。上游差距基于 VM 已有的跟踪分支，刷新不会执行 fetch。本机客户端可在 VM 的 Git 面板按文件暂存、提交和确认推送。远端领先且本地没有独有提交时，「一键更新到最新版本」会直接快进。两边都有独有提交时，预览会显示双方领先数量，并提供「合并远端更新」，保留恢复点，真正的内容冲突会停止。混合模式还可导入 GitHub 或 bundle 历史。「分支与远端」支持获取 origin、新建与切换分支、快进和合并。支持迁移预览、按块暂存和还原、储藏、交互合并与变基、GitHub PR、操作记录、独立工作树及子模块。导入保留现有工作文件，已有仓库不会被覆盖。只有显式选择 host 模式才在宿主机执行这些 Git 查询。参见 [VM Git 工作流设计](VM-GIT.md)。

从 Firecracker 切换到 QEMU 时，停机后会先备份磁盘；新后端启动失败会恢复原磁盘与状态。备份保留在实例旁的 `.backend-backups/`，不会自动删除。VM 基础镜像由 [`scripts/vm/build-image.sh`](scripts/vm/build-image.sh) 构建，所需原始文件见脚本开头说明。

### 使用界面与 CLI

Web 页面可通过 `nonoclaw --serve-http 127.0.0.1:8765` 启动。桌面版把执行轨迹、API 日志、VM Screen Viewer、视频工作室和版本号放在右上角“更多”菜单。全局设置和知识库也可从桌面菜单打开。深浅主题可直接切换。

```bash
nonoclaw --help
nonoclaw -p "检查这个项目"
nonoclaw --list-sessions
```

命令参数以 [`rust/crates/cli/src/main.rs`](rust/crates/cli/src/main.rs) 为准。README 中的构建命令见上文 [Build and verify](#build-and-verify)。
