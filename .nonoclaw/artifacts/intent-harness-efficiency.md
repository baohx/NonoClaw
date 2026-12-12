# intent: Harness 效率与运行中任务调度

- Problem: 用户要求查证 DeepSeek 与 MiniMax 最近的 harness 论文，对比 NonoClaw 的技术方向，列出并逐一实现改进。源码核对发现：工具按需发现、子代理模型路由、缓存统计等能力已经存在；真正差距是旧工具结果裁剪后无法按 ID 恢复、单 prompt 长工具链无法压缩、忙碌 session 的后续输入不能排队。
- Outcome:
  1. 研究说明两篇原始材料的性质、核心机制和适用边界；比较表逐项给出 NonoClaw 源码依据，区分已实现、部分实现、未实现和不采用。
  2. 旧工具结果保留稳定 `tool_use_id` 与恢复提示。模型可只读恢复原 session 中已持久化的结果，不修改旧消息或重执行工具。
  3. 单 prompt 工具链能安全压缩，不在 tool use 与 tool result 之间切开；普通多 prompt 会话仍优先保留完整用户轮次。
  4. 同一 session 忙碌时，WS 的后续 prompt 进入有界 FIFO，当前 run 终态后自动执行；显式取消仍只作用于当前 run，排队和终态前不并发写同一 session。
  5. 上述行为有针对性回归测试，`cargo test --all` 全绿。若发现实际行为与源码推断不符，回到 plan 修订，不扩范围。
- Affected:
  - `engine/src/compact.rs`：裁剪标记与安全切分点。
  - `engine/src/session.rs`：读取包括压缩边界前内容的历史结果，保持单 writer 和 replay 规则。
  - `tools/src/builtin/`、`engine/src/loop_.rs`、`cli/src/main.rs`：恢复工具注册与当前 session 路径传递。
  - `cli/src/serve_http/session_hub.rs`、`connection.rs`、`protocol.rs`：session 级 FIFO、入队确认和 drain。
  - `REQUIREMENTS.md`：与功能代码同 PR 更新功能点。
- Constraints:
  - Block 1 不在 run 中变化；恢复只追加新的工具调用及结果，不重写冻结前缀。
  - 不改变 subagent 深度、权限、预算与取消规则；恢复工具不得重执行原工具。
  - 队列有界、每个 prompt 只消费一次；cancel、disconnect、shutdown 和启动失败都有定义明确的处理。
  - 保留原有真实 cache token 统计；不把 provider 未提供的节省量写成实测收益，不承诺复现论文的 57% token 降幅。
  - 不做 PTC、云端常驻 Router、新 IM/GitHub 连接器、Worker 直接通信、自动改代码的 Watchdog。理由：需要更大的 provider、安全或产品边界设计，不能与三个局部修复混为一批。
  - `todo.md` 是已有未跟踪文件，不修改、不纳入提交。`docs/` 被 gitignore，研究说明随 artifact 审计链提交，原始资料只在本地引用。
- Open questions（留给 spec 回答）:
  - 恢复工具如何获取当前 session 路径，避免新建工具注册/上下文分叉，并覆盖 subagent 的 session 归属。
  - FIFO 在 WS 断连、项目切换与进程退出时怎样处理，哪些状态本轮明确不持久化。
  - 切分点应选择 assistant tool-use 消息的开头还是完整调用-结果对的末尾，如何保证 paired-message 协议。

## 资料核实（2026-12-12）

1. **MiniMax Code: Harness Engineering for Agent Efficiency**，arXiv:2612.13801，2026-12-08，53 页技术报告。原文：https://arxiv.org/abs/2612.13801 ，HTML：https://arxiv.org/html/2612.13801 。
   - 把效率写成质量非劣门下的「接受工作量 / 稀缺资源」，分 Token、Attention、Leverage 三层；不把 token 下降本身等同于优化。
   - 固定模型、不同 harness 的任务成本差异近 3 倍；230 任务内部结果相对 Claude Code 少 57% token、质量相近。论文自陈缺人工标注、盲评及跨 harness 严格受控 A/B，不能视为普适收益。
   - 具体机制：工具延迟发现与显式加载、工具调用批量执行、压缩期间冻结 prompt 前缀、用便宜 verifier 加少量昂贵 decider、Skills/Plugins/Mini Apps 能力复用。
   - 作者声明并非全部效果都来自 harness；实验用模型 M4 是 MiniMax M2.7 内部代号，有训练侧偏置可能。

2. **DeepSeek《Super-agent 设计探索：迈向更自主的 Agent 系统》**，DeepSeek Harness 团队，2026-10-31。已核实的公开形式是技术文章加 MIT 原型，不是同类的 arXiv 论文；未找到同属该工作的正式论文，不能混称。原文转载（机器之心保留原题）：https://m.163.com/dy/article/LAM1295N0511AQHO.html ；官方原型：https://github.com/deepseek-ai/dsh-superagent-prototype ；架构文档：https://github.com/deepseek-ai/dsh-superagent-prototype/blob/main/docs/007-architecture.md 。
   - Router/Worker 双层、事件驱动 Trigger、Thread Subscription 共享事件上下文、持久化任务恢复、Watchdog 将失败转为新事件。
   - 原型代码实现了接收/分派/订阅、SQLite 状态、效果队列与恢复。文章所称超过 100 任务稳定并行是经验性表述，没有公开系统性 benchmark；原型不是 NonoClaw 可直接合并的依赖。

## 源码对照摘要

| 方向 | 已有证据 | 判断 |
|---|---|---|
| 工具按需发现 | `engine/src/tool_selector.rs` 选择延迟工具；`tools/src/builtin/tool_search.rs:35-65` 按 scope 固定激活顺序 | 已实现，不重建 catalog |
| 工具结果压缩 | `engine/src/compact.rs:271-414` 只裁剪旧结果且保护 frozen prefix | 部分实现：保留 `tool_use_id`，但标记无法指导恢复 |
| 长会话压缩 | `compact.rs:94-161` 仅将 plain user prompt 当切分点 | 缺口：单 prompt 工具链原样返回，可能一直到 MaxTurns |
| 缓存与成本 | `engine/src/session.rs:78-124` 持久化原始 read/write token 和 provider dialect | 已实现，沿用指标而非新增估计公式 |
| 角色模型路由 | `engine/src/agents.rs:188-220` 子代理可选模型、推理强度、预算、容器，失败回退父客户端 | 已实现；Verifier/Decider 应作为以后受控评测，不新增路由器 |
| 单 session 写入 | `cli/src/serve_http/session_hub.rs:28-195` 的 RunLease 保证互斥与取消等待 | 基础正确，但 WS 忙时直接拒绝输入，没有排队 |
| 后台运行 | 后台 Bash 有进程内 registry；SSH 会话可恢复 | 部分实现，不等同常驻任务编排；本轮不扩建连接器 |
| Skills/Plugins | 已有技能发现、Agent Profile、Graph、MCP | 已有 Leverage 基础；缺受控采用率和成本评测，不凭文档补造能力 |
