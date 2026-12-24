# Plan: thinking 内容 Markdown 渲染 + command 键值树显示

> devflow 场景 B（新功能），小改动豁免（<~50 行、单文件为主）——intent/spec/plan 合并为本文。
> **状态：已获用户批准（2026-12-05）**，两点确认：① command 按键值提取 + `\n` 真实换行 + 缩进层次（非语法高亮）；② thinking 流式保持纯文本、结束后切 markdown 可接受。

## Intent（为什么做）

- **问题**：聊天视图中，模型的 extended thinking 以纯文本 `<pre>` 显示（`ChatView.tsx:339`），思考里出现的 markdown 结构（列表、标题、`**bold**`、代码块、表格）以原始符号显示，可读性差。
- **问题**：工具卡「Command」区（`ChatView.tsx:410`）用 `JSON.stringify(input, null, 2)`——值里的 `\n` 显示为字面转义符不换行，嵌套对象/数组与键值混在同一行难读。用户诉求：**按 key/value 提取，值内换行真实渲染，层次用缩进表示**。
- **预期结果**：thinking 结束后按 markdown 渲染；command 显示为键值树，零新依赖。

## Spec（设计规格）

### 1. ThinkingPanel 渲染（ChatView.tsx:326-342）

- 流式中（`streaming === true`）：**保持纯文本 `<pre>`**——沿用正文 `StreamingText` 的既有惯例（流式 delta 高频重渲染，全量 markdown re-parse 成本不可控；结束才切换 markdown）。
- 流式结束（`streaming` 翻 false）：`<pre>` → `<Markdown content={text} />`。
- 沿用现有 `<details>` 折叠行为与 auto-collapse 逻辑（330-332 行 useEffect 不动）。
- 样式：新增 `.thinking__body .markdown-body` 覆盖（index.html）——字号 11.5px、`--muted` 色，避免直接吃正文 15px 排版；字号小于 12px 时关闭 KaTeX/Mermaid 不必要。
- 安全：`Markdown` 组件已有 `hardenRenderedDiagram` 等安全清理，thinking 走同一管线，无新增面。

### 2. Command 键值树显示（ChatView.tsx:410 / 489 / ledger/layout.ts:272）

- 方案：新纯函数 `formatToolInput(input: unknown): string`——把对象转成键值树文本：
  - 顶层与嵌套：`key: value`（原始类型直接放值）；
  - 字符串值中的 `\n` **保留原样**（`.toolcard__pre` 的 `white-space: pre-wrap` 使其真实换行）；
  - 嵌套对象/数组另起一行并缩进 2 空格；数组元素用 `- ` 前缀；
  - 空 `{}` / 非对象 / 深嵌套 guard（>8 层或超长）退回 `JSON.stringify(v, null, 2)`，防结构炸弹；
  - 数组内对象元素同样递归 `key: value`。
- 展示：仍用现有 `.toolcard__pre`，值内 `\n` 由 CSS 真实换行，无需新组件。
- `msg.toolInput ?? {}` 逻辑不变；`sanitizeBrowserValue` redaction 已在上游完成，此处纯展示。
- 三处用户可见的 command 显示同步：ToolCard（410）、`SubagentToolCard`（489）、ledger `inputDetail`（`layout.ts:272` `safeStringify`）。
- 410 行不需要 `restoreNewlines`——那是 `⏎` 替换，用于 **Result**（412 行），Command 值内 `\n` 无此编码。

### 3. 范围外（明确不做）

- 不动 `toolInputPreview`（toolcard 头部一行预览）。
- 不动 Result 区（`restoreNewlines` 行为保留）。
- 不动后端（`protocol.rs` 线上格式已正确）。

## Plan（实现步骤）

| # | 文件 | 改动 | 预估 |
|---|---|---|---|
| 1 | `frontend/src/components/ChatView.tsx` | `formatToolInput` 纯函数 + ThinkingPanel 结束后切 `<Markdown>` + 两处 `<pre>`（410/489）换格式化文本 | ~40 行 |
| 2 | `frontend/index.html` | `.thinking__body .markdown-body` 字号/颜色覆盖 | ~8 行 |
| 3 | `frontend/src/ledger/layout.ts` | `safeStringify` → `formatToolInput`（inputDetail） | ~2 行 |
| 4 | `frontend/src/format.test.ts` + package.json `test:format` script | `formatToolInput` 单测（平面对象/嵌套/数组/`\n` 值/深嵌套 guard/非对象） | ~35 行 |
| 5 | `REQUIREMENTS.md` | 合并后 requirements-sync 补 F11 功能点 | 1 行 |

### 测试点

- `cd frontend && npx tsc -b`（build 内含）类型绿
- `cd frontend && npm run build` 构建绿
- `npm run test:format` 新单测绿；既有 `test:*` 回归
- 手工验证（用户）：流式 thinking 纯文本、结束折叠重展开后 markdown 渲染；Bash 工具卡 Command 键值树（`\n` 真换行、嵌套缩进）；ledger 详情同观感

### 风险

- **流式→markdown 切换的视觉跳变**：接受（与正文切换同一模式，用户已熟悉）。
- **thinking 含未闭合 markdown**（流中断）：`Markdown` 组件容错（ReactMarkdown 不完整语法按文本渲染），风险低。
- **超长 thinking**：lazy 门控（400 字符）自动生效。
- **键值树对超大 command**（如 NotebookEdit cell）：depth/长度 guard 退回 JSON，不会失控。

## Open Questions（已确认）

1. ~~command「格式化」的确切诉求~~ → **已确认（2026-12-05）**：按键值提取，值内 `\n` 真实换行，层次用缩进表示（非语法高亮）。
2. ~~thinking 流式阶段~~ → **已确认**：流式保持纯文本、结束后切 markdown。
