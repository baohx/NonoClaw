# NonoClaw — 需求说明书

## Why（为什么做）
把 NonoClaw 做成世界上最好用的项目开发工具：用户只处理逻辑，流程由 agent 机制化引导。

## Who（服务谁）
单机开发者 / 重 CLI 的项目开发者。

## What（做什么）— 功能点 checklist
- [ ] F1. Agent 运行时（loop、compaction、session 持久化）
- [ ] F2. serve + Web 前端（WS + REST API）
- [ ] F3. 技能/插件/图谱扩展系统
- [ ] F4. PR 合并后自动同步需求说明书（requirements-sync 脚本）
- [x] F5. 沙箱化执行环境（命令与文件操作可路由进容器，不触碰宿主机）
- [x] F6. Run 成本预算控制（按模型定价估算累计花费，超预算自动终止）
- [x] F7. SWE-bench 评测（单任务 runner 与批量跑批；评测补丁采集只含 agent 改动，排除基准脚手架产物与测试补丁路径）
- [x] F8. Prompt cache 命中率基准测试
- [x] F9. Windows 免安装便携桌面包（可搬移目录、自带 Node/Python/Git 等运行时，不含外部 MCP、插件或 Rust 工具链）
- [x] F10. 沙箱 VM 屏幕查看器（在 Web 界面内实时查看与操作运行中 VM 的画面，无需外部 VNC 客户端）
- [x] F11. 聊天视图 thinking 与工具 Command 的可读化渲染（thinking 结束后按 Markdown 渲染；工具命令参数按键值树显示，值内换行真实呈现）
- [x] F12. 工具调用死循环熔断（模型连续 3 次以相同参数调用同一工具时自动干预，打破卡死循环）
- [x] F13. 沙箱 VM 基础镜像内置默认开发工具链（Rust 稳定版 + Node LTS + Python/pip/venv，路由进 VM 的命令按开发者镜像开箱可用）
- [x] F14. 沙箱 VM 工作区随 Web UI 项目切换重定向（切换后 VM 内 /workspace 即为当前选中的项目，不沿用上一项目的文件）
- [x] F15. serve 控制台与外部拉起进程的输出隔离（自动打开的浏览器/VS Code 等子进程的输出不混入 NonoClaw 终端，杂音不再被误读为 NonoClaw 报错）
- [x] F16. 子代理最终答案防泄漏校验（工具调用语法被当作纯文本泄漏时不被误认为最终答案：拒绝接受并要求以普通文字重写答案，重试预算耗尽后显式报错，杜绝静默假"完成"）
- [x] F17. 单 prompt 长工具链会话可压缩 + 工具结果可恢复（压缩找不到 user 切分点时回退 assistant 边界，dream/headless 巨型工具结果不再恒等重放至截断；新增 RecoverToolResult 工具按 tool_use_id 从会话记录恢复被裁剪的原始结果，无需重执行工具）
- [x] F18. WS 忙碌会话有界 FIFO 排队（运行中再发 prompt 不再取消当前 run：每会话队列上限 16，回复 run_queued 排队位置，当前 run 结束后按序自动执行；队列满报 queue_full，清空对话丢弃排队 prompt，运行中输入框可继续输入）
- [x] F19. SWE-bench aider 基线对照评测（以 aider 作为替代 agent harness，在同一任务集与同一评测流程下产出可与 NonoClaw 对照的基线结果）
- [x] F20. 聊天视图跟随最新消息并保持会话状态（用户未上滚时流式输出自动贴底、缩放/会话切换后仍跟随；过期/异会话的终端帧不污染当前 run 状态与消息，刷新后 token 用量等会话状态按已完成 run 恰计一次恢复）
- [x] F21. Web 前端与桌面应用亮色主题（明暗主题一键切换，偏好本地持久化并跨标签页实时同步，首屏主题初始化无闪白）
- [x] F22. Linux 一键安装体验（install.sh 支持 dev/release 双档与可选 Electron 桌面壳、Windows NSIS 交叉打包，构建失败输出日志尾部与退出码诊断，产物暂存原子替换并安装后校验，Chromium 沙箱助手按锁定校验和可选 sudo 安装）
- [x] F23. 会话界面精简（未命名会话以净化后的摘要或「新对话」兜底显示，不暴露压缩标记原文；状态栏与会话侧栏瘦身）
