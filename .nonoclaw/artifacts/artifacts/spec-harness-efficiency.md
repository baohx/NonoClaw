# spec: Harness 效率与运行中任务调度

> intent: `.nonoclaw/artifacts/intent-harness-efficiency.md`（34d044c）
> 行号基于 34d044c，实现时以符号名为准。

## 源码核对后的范围修正

| intent 假设 | 探查结果 | 对 spec 的影响 |
|---|---|---|
| 裁剪后无法按 `tool_use_id` 恢复 | 属实。micro/prune 标记保留了 `tool_use_id` 字段，但没有任何通路按 ID 读回原文 | 需要新增只读恢复通路 |
| 单 prompt 长工具链找不到切分点 | 属实，且比 intent 描述更广：两种压缩模式都失效（见修正 B） | 修 `find_split`，两种模式同时治愈 |
| 忙碌 session 无法接收后续任务 | 属实。Run 分支先 `cancel_run_and_wait`（supersede 语义），后到的 prompt 直接顶掉正在跑的 run | 用有界 FIFO 取代 supersede（仅 WS） |

### 探查修正 B：两种模式对单 prompt 会话都返回 None

`compact.rs::find_split`（94-110 行）只认 `is_plain_user_prompt`（Text-only 或不含 ToolResult 的 user 行）作切分点，扫描从 `len - keep_recent` 起向后找。

- **Summary 模式**：dream/headless 单 prompt 会话唯一 plain prompt 在索引 0，扫描区永远命中不了 → `None`。
- **Segments 模式**：`compact_messages`（139-157 行）反向数满 `KEEP_RECENT_TURNS`（3）个 plain prompt 才更新 `idx`；单 prompt 只数到 1，`idx` 保持 `messages.len()` → `effective_keep = 0` → `find_split` 的 `split` 从 `messages.len()` 起步，循环条件立即为假 → `None`。
- **后果**：`compact_messages` 走 `Ok(messages.to_vec())` 原样重放（159-161 行），巨型 tool result 永不摘要，prompt 单调膨胀直至 MaxTurns 截断。

### 探查修正 D：WS Run 分支现状

`connection.rs` Run 分支（2137 行起）：先 `cancel_run_and_wait`（"superseded by a new run"），取消失败即拒绝；随后 `lock_transition` + `try_acquire_run`（2217 行），拿不到租约报 busy；拿到后 spawn 任务内 `set_controller` → start → 终态提交 → `run_lease.finish()`。队列的入队点、派发点、清理点都以此为准。

### 探查修正 T：恢复通路的数据面

- `ToolCtx`（tools/src/tool.rs:156）无 session 字段；`ToolExecutionContext`（executor.rs:113）在 engine 侧唯一构造点是 `loop_.rs:3365`。恢复工具需要在这条链上新增只读的 session 访问。
- `Session::path()`（session.rs:251）可拿到 JSONL 路径；文件是扁平判别联合（每行一个 `SessionEntry`），压缩边界前的原始记录仍在文件里（append-only + boundary 标记），按 `tool_use_id` 扫全文件即可覆盖边界前内容。
- micro 标记文本形如 `…[{count} total chars; [micro-compact]]…`，prune 标记 `[middle pruned]`，aged 标记 `[aged]`。

## F1 单 prompt 长工具链安全压缩

**改动**：`find_split` 增加 fallback——按原逻辑扫不到 plain user prompt 时，改为扫描「assistant 消息开头，且其前一条 user 消息含有 ToolResult block」的位置。协议保证 assistant 的全部 tool_use 的结果都紧跟在其后的 user 消息里，因此该切点不会拆散任何 use/result 对：切点前的对完整进摘要前缀，切点后的对完整保留。

**规则**：
1. 优先级不变：plain user prompt 候选优先，fallback 仅在原扫描失败时启用。
2. `split > 0` 约束保留（索引 0 无物可摘要）。
3. Segments 模式经 `effective_keep = 0` 走同一 fallback，无需单独改。
4. 不改 Block 1、不改缓存断点逻辑；切分仍然只决定摘要前缀与保留尾的边界。

**验收**：
- 单测：单 prompt + 长工具链（user → [assistant(tool_use) → user(tool_result)]×N）在两种模式下都能返回 `Some(split)`，且 split 处消息为 assistant、前一条含 ToolResult；多 prompt 会话行为与现状逐字节一致（现有 find_split 测试不动）。
- 单测：切点不在 tool_use 与其 result 之间（构造后遍历断言配对完整）。
- `compact_messages` 对该场景不再走 identity 分支（mock client 收到摘要请求）。

## F2 可恢复的工具结果裁剪

**改动**：新增 builtin 只读工具（暂名 `RecoverToolResult`）：

- 输入：`tool_use_id`（必填）。输出：该 ID 在当前 session JSONL 中的原始 tool result 文本（含 error 标记），作为**新的**工具调用结果追加进 transcript。
- 数据面：从 `ToolCtx` 新增的只读 session 访问器读取 JSONL 全文件（覆盖 compaction boundary 之前的记录），按 `tool_use_id` 精确匹配 `tool_result` block。实现上经 `ToolExecutionContext` → `ToolCtx` 传一个 `session_reader: Option<...>`（闭包或 trait 对象，返回原始行迭代），engine 在 `loop_.rs:3365` 构造点接入 `Session::path()`；headless/subagent 无 session 时为 `None`，工具返回明确的不可用错误。
- 不变量：不修改旧消息、不重写冻结前缀、不重新执行原工具；subagent 深度/权限/预算规则不变；恢复工具本身不产生 session 写入。
- 错误语义：ID 不存在 / 结果从未持久化 / 无 session 访问 → `is_error` 结果，说明原因，不 panic。
- 裁剪标记文案补一句恢复提示（提及可用恢复工具），标记保持幂等（现有 `contains(MICRO_MARKER)` 判定不受影响——新文案包含原标记字符串）。

**验收**：
- tools crate 单测：对含 boundary 前记录的临时 JSONL，按 ID 恢复出原文；未知 ID、无 session 访问两条错误路径。
- engine 集成测试：micro 裁剪后的结果经恢复工具读回，与裁剪前原文一致；旧消息字节不变。
- `cargo test --all` 全绿；恢复工具不出现在 subagent registry 的深度违规场景（遵守现有注册过滤）。

## F3 WS 忙碌会话有界 FIFO

**改动**（仅 WS；REST `/api/run` 语义不变）：

- 队列归 `SessionHub`（`session_hub.rs`）：`HashMap<session_id, VecDeque<QueuedRun>>`，容量上限 `MAX_QUEUED_RUNS = 16`。QueuedRun 携带 Run 消息全部字段 + 入队连接的 `project_generation`。
- **入队**：Run 分支中，当前 session 有 active run 时不再 supersede，改为：队列未满 → 入队 + 发 `run_queued` ack（新 ServerMsg：`session_id`、`position`）；队列已满 → 拒绝（Error，`queue_full`）。原 supersede 取消逻辑仅在队列为空且 session 空闲时根本不触发——即移除 Run 分支里的无条件 `cancel_run_and_wait`，改为「空闲直接起跑；忙碌入队」。
- **派发**：run 终态路径（spawned task 里 `run_lease.finish()` 之后）通知 hub 弹出下一条；由**仍存活且 generation 匹配**的连接执行启动（连接 loop 收到内部派发信号后走与普通 Run 相同的启动段）。断线重连或第二个连接握手时也触发一次 drain（幂等：hub 弹出即从队列移除，只消费一次）。
- **取消**：显式 cancel 仍只取消当前 run，队列保留；项目切换先取消当前 run 并清空该 session 队列；进程 shutdown 队列随进程丢弃（本轮不持久化）。
- **一致性**：排队期间 prompt 只消费一次；派发失败（如 client build 失败）按现有错误路径报告给派发连接，该条丢弃不重入队。
- 前端：发送侧在 run 进行中允许继续发送（当前若输入被 `agentRunning` 禁用则放开，并显示「已排队 (位置 n)」系统消息）；`run_queued`/`queue_full` 加入 dispatch；队列被清空时（切换项目）无可视残留。旧前端收到未知 ServerMsg 走 switch 无匹配 → 无操作，向后兼容（实现时核实 websocket.ts:328 switch 尾部行为）。

**验收**：
- hub 单测：入队/弹出/上限/清空；弹出唯一性（两次 drain 不重复）。
- connection 集成测试（现有 WS 测试 harness）：busy 时第二条 Run 得到 `run_queued` 而非取消当前 run；当前 run 终态后第二条自动启动且顺序保持；cancel 不清队列；项目切换清空队列；第 17 条被拒。
- `tsc --noEmit` 零错误；手动冒烟：浏览器连发三条 prompt 顺序执行。

## PR 拆分与验收汇总

- PR A（F1+F2，engine/tools）：spec 两个特性 + 各自回归测试。
- PR B（F3，cli/frontend）：FIFO + 协议 + 前端。
- 每个 PR 同步 `REQUIREMENTS.md` 新增功能点（接续 F17+）；本 spec 实现后回填「实现回填」节。
- 全量验收：`cargo test --all`、`cargo fmt --check`、`cargo clippy`（零新警告）、`tsc --noEmit`、WS 手动冒烟。
- 不新增「估计节省」指标；不承诺复现论文数字。
