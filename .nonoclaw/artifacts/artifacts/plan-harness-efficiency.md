# plan: Harness 效率与运行中任务调度

> intent: `intent-harness-efficiency.md`（34d044c）| spec: `spec-harness-efficiency.md`（d997250）

## 执行环境

- 本环境**有 cargo**（1.97.1），Rust 改动本地验证：`cargo test --all` + `fmt --check` + `clippy`。
- 前端：`tsc --noEmit` + `npm run build` 本地可跑。
- 基线：main `d997250`。

## PR 序列

| PR | 内容 | 验收 | 依赖 |
|---|---|---|---|
| **A** | F1 `find_split` fallback + F2 恢复工具（engine/tools） | 红→绿回归测试；cargo 全绿 | 无 |
| **B** | F3 hub 有界 FIFO + `run_queued` 协议 + 前端（cli/frontend） | hub/连接测试；tsc 零错误 | A（独立，但串行求稳） |

## PR A 步骤（TDD：每步先写红测试）

1. **F1 红测试**（`engine/src/compact.rs` tests 模块）：
   - `find_split_single_prompt_long_tool_chain_falls_back_to_assistant_boundary`：构造 `user → [assistant(tool_use) → user(tool_result)]×8`，`keep_recent=4`，断言 `Some(split)` 且 `messages[split]` 是 assistant、`messages[split-1]` 含 ToolResult block。
   - `find_split_fallback_never_splits_tool_pair`：遍历切点两侧，断言每个 tool_use 的 result 与其在同一侧。
   - `find_split_multi_prompt_behavior_unchanged`：现有多 prompt 用例断言值不变（若已有同名测试则直接跑确认绿）。
   - 跑测试确认红（当前返回 `None`）。
2. **F1 实现**：`find_split` 原扫描失败后加 fallback 扫描（同一起点，条件换为「assistant 且前一条含 ToolResult」）；`split > 0` 保留。跑测试转绿；`compact_messages` 对单 prompt 链不再 identity（已有 mock client 测试基础设施的话补一条，没有则以下一条集成测试覆盖）。
3. **F2 红测试**（`tools/tests/` 或 builtin 模块内）：
   - 临时 JSONL：`session` 头 + 若干 `message` 行（含 boundary 前的 assistant tool_use + user tool_result）+ `compaction_boundary`；构造 `session_reader` 返回行迭代；断言按 ID 恢复出原文。
   - 错误路径：未知 ID → `is_error` 含说明；`session_reader: None` → `is_error` 说明不可用。
4. **F2 实现**：
   - `tools/src/tool.rs`：`ToolCtx` 增加 `session_reader: Option<&'a dyn SessionReader>`（新 trait，`fn tool_result(&self, tool_use_id: &str) -> Option<SessionToolResult>`，同步只读）。放 `ToolCtx` 而非 `ToolOptions`，因为它借用 engine 持有的 `Session`。
   - `tools/src/builtin/recover_tool_result.rs`：新工具，`snippet()` ≤80 chars，注册进 `builtin/mod.rs`。
   - `tools/src/executor.rs`：`ToolExecutionContext` 增加同名字段并在 `executor.rs:260` 构造点透传。
   - `engine/src/loop_.rs:3365`：构造点接入 `SessionToolResultReader`（持 JSONL 路径，调用时读文件扫 `tool_use_id`，覆盖全文件含 boundary 前）。subagent/headless 无 session → `None`。
   - micro/prune 标记文案追加恢复提示（保留原标记子串，幂等判定不破）。
5. **engine 集成测试**：micro 裁剪 → 恢复读回与原文一致；断言旧消息字节不变。
6. PR A 收口：`cargo test --all` + fmt + clippy；`REQUIREMENTS.md` 增 F17（单 prompt 链安全压缩）、F18（工具结果可恢复）；commit + push + PR。

## PR B 步骤

1. **hub 红测试**（`session_hub.rs` tests 或 serve_http 测试模块）：
   - 入队/弹出 FIFO 顺序；上限 16 拒绝第 17 条；`clear_queue` 清空；弹出唯一性。
2. **hub 实现**：`SessionHub` 增 `queued_runs: Mutex<HashMap<String, VecDeque<QueuedRun>>>`；`enqueue_run` / `pop_queued_run` / `clear_queue`；`QueuedRun` 含 Run 全字段 + 入队连接的 `project_generation`。
3. **connection 改造**：
   - Run 分支：移除无条件 supersede；`has active run` → 入队（满则 `queue_full` Error）；空闲 → 直接走现有启动段。
   - 终态路径 `run_lease.finish()` 后向 hub 请求派发：有下一条 → 通过连接内部通道触发启动段；连接已死 → 留在队列，等重连握手 drain。
   - 显式 cancel：只取消当前 run，不动队列。项目切换：取消 + 清空。shutdown：随进程丢弃。
   - 新 ServerMsg `RunQueued { session_id, position }`。
4. **connection 集成测试**：busy 时第二条 Run → `run_queued`（且当前 run 未被取消）；终态后自动顺序启动；cancel 保留队列；项目切换清空。
5. **前端**：`types.ts` 增 `run_queued`；`websocket.ts` dispatch 增 case（系统消息「已排队 (位置 n)」）；运行中允许继续发送（核实 `agentRunning` 禁用的控件并放开输入框）；`transitions.ts` 计数不变。`tsc --noEmit` + `npm test`。
6. PR B 收口：`cargo test --all` + fmt + clippy + tsc + 手动 WS 冒烟（连发三条 prompt 顺序执行）；`REQUIREMENTS.md` 增 F19（WS 忙碌会话有界 FIFO）；commit + push + PR。

## 硬性纪律

- 先红后绿：每个行为修复必须先有能复现缺口的失败测试。
- 不动无关文件；`todo.md` 保持未跟踪。
- Block 1 字节稳定不变；恢复只追加新结果，不改旧消息。
- REST `/api/run` 语义不变。
- 测试计数不净减。

## 完成标准

- PR A + PR B 合并，`cargo test --all` 全绿、clippy 零新警告、`tsc --noEmit` 零错误。
- REQUIREMENTS.md F17-F19 勾选（PR 合并 + 测试绿后）。
- bead 存档收尾。
