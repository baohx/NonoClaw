# B1 归因报告（2026-12-06，宿主机 cache_audit.py 30 天窗口）

> 数据：521 runs / 430 steady（turns≥3）/ 315 真实（排除 116 个 `run-1` mock）。
> 210 legacy（无 api_format，靠计数器形状启发式分母）。

## 整体

| 指标 | 值 |
|---|---|
| token 加权命中率 | **89.2%**（接近 intent 的 90% 目标） |
| p50 / p90 | 0.87 / 0.94 |
| 未命中 token 总量 | 70.5M（真实 run） |

## 未命中 token 分布——推翻「低命中率 = 大浪费」直觉

| 命中率桶 | n | 未命中 | 占比 |
|---|---|---|---|
| <0.6 | 14 | 7.6M | 10.7% |
| 0.6-0.8 | 89 | 19.7M | 27.9% |
| **0.8-0.95** | **176** | **36.2M** | **51.3%** |
| ≥0.95 | 36 | 7.1M | 10.1% |

→ 51% 浪费来自「好」run；修低命中率 run 上限只有 10%。

## 击穿源归因

| 源 | 证据 | 判定 |
|---|---|---|
| **compaction**（full + micro） | ≥15 次压缩的 74 run 贡献 54.4% 未命中；top run 140turn/109comp、200/133 | **结构性**。full = summary 重写前缀（定义如此）；micro 已有 `frozen_idx` 封印保护（loop_.rs:1304-1310），只改旧 turn，partial hit 是有意权衡（loop_.rs:2412-2419 注释） |
| 工作负载 tool-heavy | 模式 A 6 run：glm-5.3，452 user msgs/1.89M 字符，21 comp/32 turns | 结构性——大量工具输出必然触发压缩 |
| 冷启动 / 短 run | 3 run hr 0.33-0.47，cmp 0-4 | 结构性 |
| legacy 零读 | 1 run 47K 输入 0 命中 | 数据缺陷（无 api_format 无法判方言） |

## 结论

**无剩余可消除击穿源。** Block 1（第 8 轮证 byte-stable）、tools（append-only）、Block 2（本轮证 per-run 稳定）三个结构源全排除；运行时击穿全部来自压缩，压缩本身是必要功能且已缓存感知设计。

**B2 不立项。** B 部分按 spec 收口条件「全是结构性 → 如实报告」结束。

## 可选后续（不在本任务范围）

- 审计表暴露 `run-1` mock run 116 个污染统计——run_outcome 写入点若能区分测试/探针 session（scratch cwd 已有约定，见 fact），审计可更干净。
- legacy 行 210 个：新行已落 api_format，随时间自愈。
