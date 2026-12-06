# intent: 代码瘦身 + 提速（C 路线：先 B 提速、后 A 瘦身）

- Problem: 用户要求「代码量减半 + 执行速度翻倍，不改功能」。基线测量（2026-12-06）
  推翻了字面目标：Rust src 74,663 行中内联测试 24,520（33%）、空行+注释 11,146（15%），
  真正生产逻辑仅 ~39K（52%）。字面「减半」只能靠砍测试/注释达成——那是数字游戏，
  不叫改进。速度侧本环境（Bash 沙箱 + VM 均无 cargo）无法实测，且 agent 引擎一个
  turn 的 wall-clock 大头是 LLM 网络推理，本地计算翻倍用户无感。
- Outcome（可验证）:
  - **B 部分（提速）**：指标 = prompt cache 命中率 / 未命中 input token 数。
    目标：把跨 turn 的缓存击穿源消灭到只剩「结构性不可避免」那一类，使**稳态
    cache 命中率 ≥ 90%**（每 run 汇总口径，从 run_outcome input_tokens /
    cache_read_tokens 算），未命中 input token 较基线 **-50%**。
  - **A 部分（瘦身）**：全库系统性去重，**-5~8% 总行数（≈4.5~7K 行）**，零功能变化。
  - 两部分验收：`cargo test --all` 全绿 + `tsc --noEmit` 零错误 + clippy 零警告。
- Affected: B → `engine/src/prompt.rs`（Block 2 组装）、`engine/src/context.rs`
  （git 上下文）、`engine/src/loop_.rs`（system_blocks 重建路径）、`api/src/client.rs`
  （cache_control 断点注入）。A → `api/src/client.rs`（4 provider 扇出）、
  `engine/src/settings.rs`、`cli/src/serve_http/*`、`frontend/src/store/slices.ts`。
- Constraints:
  - **零功能变化**（用户硬约束）：API 契约、REST/WS 协议、会话 JSONL 格式、
    用户可见行为均不变；测试只允许「随重构移动/合并」，不允许净删除测试断言数。
  - **架构不变量**（NONOCLAW.md）：Block 1 跨 run byte-stable 已有行为检查保护，
    不许为压缩而破坏；prompt cache 语义不许改变；subagent 深度/并发上限不变。
  - **B 完成标准** = 「除结构性击穿源外无剩余可消除的击穿源」+ hit_rate 分布改善。
- Open questions（留给 spec 回答）:
  - Q1: Block 2 当前每 turn 刷新 date/git/status，实测的跨 turn 字节变化频率是？
    需先量化（写统计脚本/测试）再决定挪 date 出 Block 2 还是降频。
  - Q2: A 部分去重候选清单（哪些文件、行数、预期收益）。
  - Q3: 「稳态 hit_rate ≥ 90%」的分母口径——沿用 dream 简报已有的 run 级汇总
    口径，不做新的口径创新。
  - Q4: 通用框架/抽象层是否允许——倾向不允许（NONOCLAW.md「避免过早抽象」+
    用户「不减功能」约束），只做「3 次以上重复的直白去重」。

## 证据基线（intent 阶段已有实证，spec 不重问）

- Block 1 byte-stable：bead `20261122-verified-improve-loop-token-cache` 第 8 轮
  「写行为检查 `cached_block1_is_byte_stable_across_rebuilds` 落成即绿」→ 已排除。
- tools 数组：bead `prompt-cache-tools-churn`（2026-09-19）append-only 修复已落地
  → 结构性击穿源只剩 Block 2 漂移 + 不可避的新字节。
- dream 简报已有 cache 段（bead `cache-hit-rate-run-metric`，分母 bug 已知已修）。
- 速度的本地开销不是瓶颈：一个 turn 的 wall-clock 大头是 LLM 推理；cache 命中
  直接缩短 TTFT（首字延迟）+ 减少计费 token，这才是用户可感知的「提速」。

## 历史修复归档（已修，不重做）

- compaction 负节省棘轮（PR #39）：压缩结果比原文大 → apply 门校验 chars 收缩。
- 压缩相关其他修复见 git log（PR #15/#16）。
- tools 数组跨 run 字节漂移：append-only + sticky union（bead `prompt-cache-tools-churn`）。
- Block 1 重建破坏缓存假设：第 8 轮证伪，无 bug。

## 环境约束（如实记录）

- 本 session 的 Bash 沙箱与 microVM 均**无 cargo**（VM 2 核/1GB），无法本地构建/测试。
  所有 code 改动将推 branch → CI 或由用户在宿主机跑 `cargo test --all` 验证。
  **不在无验证环境里提交 Rust 改动。**
