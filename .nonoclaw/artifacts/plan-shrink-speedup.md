# plan: 代码瘦身 + 提速（C 路线）

> intent: `intent-shrink-speedup.md` | spec: `spec-shrink-speedup.md`（bb58189）

## 执行环境（决定了本 plan 的形状）

- 本 session 沙箱 **无 cargo**，且 `~/.nonoclaw/projects/`（session 数据）**不在 NFS 挂载内**。
- 因此：Rust 改动全部走「branch → 推送 → 宿主机/CI 验证」回路；B1 统计脚本由用户在宿主机执行。
- 基线：main `8f653f5`（代码）+ `e96398b`/`bb58189`（artifacts）。Rust src 74,663 行 / 前端 ~15K / 合计 ~90.7K。

## PR 序列（每个 PR 独立可回滚、独立验收）

| PR | 内容 | 预期 diff | 验收 | 依赖 |
|---|---|---|---|---|
| **#1** | **B1 度量脚本** `scripts/cache_audit.py`（离线，只读 session JSONL，输出 run 级 hit_rate 分布 + 低命中 run 归因表）+ 用法说明 | +~150 行（新增） | 脚本在宿主机跑通，输出归因表 | 无 |
| **#2** | **B3/A1 死参数清理**：删 `_system`/`_memory` 参数（prompt.rs:343/563/565）+ 更新 loop_.rs 调用点（1909/2268） | -~15 行 | cargo test 全绿；无行为变化 | 无 |
| **#3** | **A2 provider 尾部组装去重**（client.rs 四个 serialize_body_* 的 tool_choice / temperature / reasoning_effort / extra_body 合并段） | -~120-200 行 | golden/序列化测试逐字节相同；cargo test 全绿 | 无 |
| **#4** | **A3 settings.rs 默认表去重** | -~300-600 行 | cargo test 全绿；settings 往返序列化测试不变 | 无 |
| **#5** | **A4 serve_http handler 去重** | -~300-600 行 | cargo test 全绿；REST/WS 契约测试不变 | 无 |
| **#6** | **A5/A6 前端去重**（slices.ts reducer / InsightRail 分支 / 常量表） | -~200-400 行 | tsc --noEmit 零错误；npm test 全绿 | 无 |
| **#7** | **B2 归因修复**（只在 B1 产出非结构性归因时立项） | 视归因而定 | 先红后绿的度量检查 + cargo test 全绿 | **#1 的归因表** |

## 分阶段执行顺序

```
Stage 1（无依赖，可并行）
  #1 写脚本 → 用户跑 → 归因表            [等宿主机执行]
  #2 死参数（最安全，先验证验证回路本身） [立即可做]
Stage 2（串行，按收益/风险比排序）
  #3 provider 尾部组装（最危险，单独 PR + golden 护航）
  #4 settings.rs
  #5 serve_http
Stage 3
  #6 前端
  #7 B2（若 B1 有归因）
收口
  行数对比 → REQUIREMENTS.md 同步 → bead 存档
```

## 每步的硬性纪律

- **不动测试**：`#[test]` / `#[tokio::test]` 计数在每次 PR 前后不净减；测试允许随重构移动/合并。
- **wire 字节不变**：#3 需要用序列化测试证明 payload 逐字节相同（若没有现成 golden 测试，先补一个红测试再重构）。
- **先红后绿**：#7 的每个修复必须先写红检查，再改，再转绿。
- **无 cargo 不提交 Rust 改动**：Rust 改动只推 branch，由宿主机/CI 跑 `cargo test --all` + clippy；红了回滚该 PR。
- **B 部分不在无归因时改 prompt 结构**。

## 完成标准

- A 部分：总行数 -5~8%（≈4.5~7K）。**如实说明**：当前候选保守估算只有 1~2.3K，要达 -5~8% 需候选项大幅超预期或经用户批准扩展到测试整理——plan 在 #4/#5 后设**中期评估点**，用实测行数决定是否扩范围。
- B 部分：归因表产出；若有可消除击穿源 → 修复后 hit_rate 稳态 ≥90%、未命中 token -50%；若全是结构性 → 如实报告「无可消除源」并收口。
- 全程：`cargo test --all` 全绿 + `tsc --noEmit` 零错误 + clippy 零警告。
- 收口：行数对比表 + REQUIREMENTS.md 同步 + bead 存档。
