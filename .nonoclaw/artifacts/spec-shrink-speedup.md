# spec: 代码瘦身 + 提速（C 路线）

> intent: `.nonoclaw/artifacts/intent-shrink-speedup.md`（e96398b）

## 实证修正（探查阶段推翻了 intent 的两个假设）

| intent 假设 | 探查结果 | 对 spec 的影响 |
|---|---|---|
| Q1: Block 2 每 turn 刷新 date/git/status 造成漂移 | **date 仅 per-day**（context.rs:183 `%Y/%m/%d`）；**git status 不在 system prompt**（走 append-only user 消息，loop_.rs:1847/3572）；memory 在 refresh 时被忽略（prompt.rs:565 `_memory` 死参数） | B 部分**不能**以「修 Block 2」为目标——它本来就稳定。目标改为「度量定位真实击穿源」 |
| Q2: client.rs 4 provider 扇出有大面积同构重复 | 四个 `serialize_body_*` 的 wire 语义不同（tool_calls 数组 / 扁平 function_call / contents），强行抽象违反 Q4 | A 部分 client.rs 收益**下调**，只取尾部组装段 |

## B 部分：提速（cache 命中率）

**目标**：稳态 run 级 cache 命中率 ≥ 90%，未命中 input token -50%。

**策略转向**：Block 1（第 8 轮已证 byte-stable）+ tools（append-only）+ Block 2（本轮实证 per-run 稳定）三个结构源都已被排除。剩余击穿源只可能在**运行时行为**里，必须用度量定位，不能凭猜测改代码。

### B1. 击穿源定位（先度量，后动手）

- 数据源：`run_outcome` 已落盘 `input_tokens / cache_read_tokens / cache_creation_tokens`（bead `cache-hit-rate-run-metric`）。dream 简报已有【Cache 简报】段。
- 任务：写离线统计脚本（**不进生产代码**，放 `scripts/`），扫 `~/.nonoclaw/projects/*/sessions/*.jsonl`，按 run 汇总 hit_rate，输出分布（p50/p90）+ 低命中 run 的共性（provider、turn 数、是否发生过 compaction / tool_search 激活 / skills 变化）。
- **验收**：产出一份带数字的击穿源归因表。若无低命中 run（已 ≥90%）→ B 部分直接判定完成，不改代码。
- 备选方案（若统计无法在本环境跑——需读用户 session 数据）：用 session_search / Read 抽样最近 20 个 run 的 run_outcome 行手工归因。

### B2. 按归因修复（归因表出来后才立项）

- 预期候选（仅列可能性，**未验证**）：compaction 后全量重置（结构性，不可修）；tool_search 激活导致 tools 增长（一次性，append-only 已最优）；`<skills>` 动态 metadata 在 run 中途变化（prompt.rs:589）；finalization system 块追加（loop_.rs:2705）。
- 每项修复必须：先有「能写红的度量检查」，再改，再验证转绿。禁止无归因的 prompt 结构改动。

### B3. 死参数清理（A/B 交界，零风险）

- `build_system_blocks_with_profile_measured_and_limits` 的 `_system`（prompt.rs:343）、`refresh_context_block_with_limits` 的 `_system`/`_memory`（prompt.rs:563/565）完全未使用。删除参数 + 更新调用点（loop_.rs:1909/2268）。
- **注意**：这是**改签名**，属于 A 部分的重构范畴但服务于 B 的语义清晰。零行为变化。

## A 部分：瘦身（去重）

**目标**：-5~8% 总行数（≈4.5~7K），零功能变化，测试断言数不净减。

**原则**：只做「3 次以上重复的直白去重」，不建抽象层（intent Q4）。估算基于探查，**每项在 plan 阶段用精确行号复核后再定**。

### 候选清单（保守估算）

| # | 候选 | 位置 | 类型 | 预估可省 | 风险 |
|---|---|---|---|---|---|
| A1 | 死参数（同 B3） | prompt.rs:343/563/565 + loop_.rs 调用点 | 死代码 | ~10 | 零 |
| A2 | 4× serialize_body 尾部组装（tool_choice / temperature / reasoning_effort / extra_body 合并） | client.rs:1376-2510 各函数尾 | 结构重复 | ~120-200 | 中（wire 字节必须不变） |
| A3 | settings.rs 默认表 / 重复 serde 模式 | settings.rs（4730 行） | 待探查 | ~300-600 | 低-中 |
| A4 | serve_http handler 模式（参数解析 / 错误响应 / JSON 构造） | cli/src/serve_http/* | 待探查 | ~300-600 | 中 |
| A5 | 前端 slices.ts reducer 分支 / InsightRail 渲染分支 | frontend/src | 待探查 | ~200-400 | 低 |
| A6 | 重复字符串常量表（provider 名 / model 名 / 错误消息） | 全库 | 文本重复 | ~100-300 | 低 |

- A3~A6 在 plan 阶段必须先做精确探查（行号范围 + 重复次数），估算无依据的候选项**砍掉**。
- 总额：保守 ~1.0-2.1K（占 90.7K 的 1.1~2.3%）。**spec 如实承认：要达到 -5~8% 需要候选项大幅超预期，或扩大范围到内联测试的合并整理（那属于「测试重构」，需用户单独批准）。**

### 验收（两部分共用）

- `cargo test --all` 全绿；`tsc --noEmit` 零错误；clippy 零警告。
- 测试断言数不净减（`#[test]` / `#[tokio::test]` 计数前后对比 ≥ 原值）。
- wire 字节不变：A2 完成后，用现有 client.rs 序列化测试（含 golden 快照若有）验证 payload 逐字节相同。
- **环境约束**：本环境无 cargo，每个 PR 推 branch 后由宿主机/CI 验证；CI 红则不得合并。

## 非目标（明确不做）

- 不砍测试、不砍注释凑行数。
- 不改 Block 1 内容 / prompt cache 语义 / 4 断点配额。
- 不引入 provider 抽象层 / 通用序列化框架。
- 不做本地计算微优化（BPE、context 组装）——wall-clock 无感。

## 风险

- B1 若发现击穿源是「compaction 后全量重置」→ 结构性，B 部分收口为「无可消除源」并如实报告。
- A2 改 wire 序列化——最危险的项，必须 golden 测试护航，且单独 PR。
- 无 cargo 环境 → 依赖宿主机验证回路，迭代周期长。
