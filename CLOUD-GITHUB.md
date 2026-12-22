# 让云端 VM 独立访问 GitHub

在常开的 Linux 服务器上运行 NonoClaw 后端和隔离的 QEMU VM。笔记本通过 SSH 隧道访问网页，可以在任务运行期间断网或关机。服务器必须保持运行，并能访问 GitHub 和模型服务。服务器停止、后端退出或任务等待人工确认都会暂停或中断工作。任务不会在服务器重启后自动恢复。

一个服务实例绑定一个项目、一个仓库和一个 GitHub App 安装。签名私钥存放在服务器的项目目录外，短期令牌只在后端内存中缓存。VM 通过 SSH 反向转发访问 Git。默认只读。可选的写权限限于一个工作分支。VM 内任何程序都能使用该通道，开启后无需逐次点击确认。请只给受信任的项目开启，检查该分支可能触发的 Actions 工作流，并在 GitHub 保护正式分支。

## 1. 准备服务器和 GitHub App

1. 选用支持 KVM 或嵌套虚拟化的 Linux 服务器。用专用普通用户登录，确认能读写 `/dev/kvm`。按 [README](README.md) 准备 VM 镜像和模型配置。用 `bash rust/install.sh --no-electron` 安装包含本功能的版本。
2. 在 GitHub [创建专用 GitHub App](https://github.com/settings/apps/new)。无需 Webhook。仓库权限只开 Contents 读取，推送时改为读写。面板查看 PR 另需 Pull requests 读取。将 App 只安装到目标仓库，记下 App ID 和安装页面 URL 末尾的 Installation ID。权限变更后确认安装方已同意。
3. 生成 RSA 私钥，通过安全通道放到服务器。不要上传到项目、聊天、VM 或 settings.json。模板使用 `~/.config/nonoclaw-cloud/app.pem`，仅允许 0400 或 0600 的普通文件。服务器账号、能访问其文件的进程和本机 MCP 工具必须可信。避免让其他用户访问服务端口，不要将端口暴露给公网。
4. 将服务器 `~/.nonoclaw/settings.json` 的 `vm` 配置为以下内容，保留已有模型等设置。

```json
{"defaultExecution":"vm","backend":"qemu","workspaceMode":"isolated"}
```

## 2. 配置常驻服务

以下命令在服务器的 NonoClaw 源码目录执行。示例项目是 `~/projects/example`。改路径时，同时修改服务中的 WorkingDirectory 和 NONOCLAW_GITHUB_APP_PROJECT。已有项目若存在宿主机 .git，其 origin 必须与配置一致。已有 VM 内 Git 仓库无需重新初始化。

```bash
install -d -m 700 ~/.config/nonoclaw-cloud ~/.config/systemd/user ~/projects/example
install -m 600 /安全目录/下载的私钥.pem ~/.config/nonoclaw-cloud/app.pem
install -m 600 scripts/vm/github-app.env.example ~/.config/nonoclaw-cloud/app.env
install -m 644 scripts/vm/nonoclaw-cloud.service ~/.config/systemd/user/
${EDITOR:-nano} ~/.config/nonoclaw-cloud/app.env
```

填写两个 ID 和 `OWNER/REPO`，不带 `.git`。如需推送，取消 `NONOCLAW_GITHUB_APP_PUSH_BRANCH=bot/test` 的注释，使用专用非默认分支。配置只接受完整分支名，禁止通配符、main 和 master。系统不会自动识别其他名称的默认分支。分支限制由后端执行，GitHub 的 Contents 权限本身是仓库级的。Git 面板遵守相同限制，App 模式的 PR 仅可查看。此模式不使用个人 gh 凭据。

```bash
sudo loginctl enable-linger "$USER"
systemctl --user daemon-reload
systemctl --user enable --now nonoclaw-cloud.service
systemctl --user status nonoclaw-cloud.service
journalctl --user -u nonoclaw-cloud.service -n 50
```

执行 `loginctl` 让用户服务在登出后继续运行。修改配置、轮换私钥或收回无人值守权限后，先等当前任务结束，再执行 `systemctl --user restart nonoclaw-cloud.service`。立即撤权可在 GitHub 停用该安装。停用服务用 `systemctl --user disable --now nonoclaw-cloud.service`。

## 3. 验证笔记本离线时的读写

在笔记本运行 `ssh -N -L 127.0.0.1:18765:127.0.0.1:8765 用户名@服务器`，访问 <http://127.0.0.1:18765>。用已有仓库或在「文件与 Git」导入 GitHub 历史。空工作区也可直接在 VM 的项目目录执行 `git clone https://github.com/Org/Example.git .`。首次克隆请使用与配置大小写一致的地址并保留 .git 后缀。

在 VM 项目目录执行 `git ls-remote --get-url origin`，应显示指向 127.0.0.1:39471 的仓库地址。执行 `git config --get nonoclaw.pushBranch` 可查看授权分支。只读模式下该项为空。用 `git fetch origin` 验证读取。首次创建新的测试分支时，先确认远端没有同名分支，并确保工作区干净。以下示例会向已授权的测试仓库写入一个空提交。

```bash
git switch -c bot/test
git commit --allow-empty -m "Verify cloud Git access"
nohup sh -c 'sleep 90 && git push -u origin bot/test' </dev/null >/tmp/cloud-push.log 2>&1 &
```

关闭笔记本或断开 SSH 隧道。稍后重连，核对 VM 中的 `/tmp/cloud-push.log` 和 `git ls-remote origin refs/heads/bot/test`。已有分支只允许快进，禁止删除、标签和多引用推送。遇到分叉应先取回并合并。短期令牌剩余不足五分钟会在下一次访问时刷新。读请求收到 401 后最多续期重试一次，写请求不自动重放。写入失败时先核对远端提交。

## 本地隔离回归测试

在有 KVM、OpenSSL 3、Git、已构建镜像和 Rust 依赖缓存的 Linux 机器运行 `python3 scripts/vm/test-github-app.py`。测试创建独立的临时 HOME、磁盘、RSA 密钥和本地 Git 远端。它使用真实 QEMU 和 SSH，检查签名、短期授权续期、通道重建、断开控制连接后的两次推送、越权拒绝以及主分支不变。测试端点只在 Rust 测试构建中可用。

参考 [GitHub App JWT](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-json-web-token-jwt-for-a-github-app) 和 [安装令牌接口](https://docs.github.com/en/rest/apps/apps#create-an-installation-access-token-for-an-app)。
