export type SddDoc = "spec" | "design" | "tasks" | "acceptance";
export type SddAction = {
  kind: "status" | "init" | "free" | "new" | "save" | "approve" | "select" | "advance" | "rework";
  version?: string;
  id?: string;
  title?: string;
  doc?: SddDoc;
  text?: string;
};
export interface SddView {
  criteria?: {id: string; text: string; passed: boolean}[];
  enabled: boolean;
  version: string;
  active: string;
  items: {id: string; title: string; stage: keyof typeof nextSteps; done: number; total: number}[];
  docs: Record<SddDoc, string>;
}
export type SddResult = {
  type: "sdd_result"; cwd: string; request_id: number; view: SddView | null; error: string | null;
};

const nextSteps = {
  draft: "澄清需求边界、非目标和验收标准，先向我确认疑问。仅完善 spec.md，等待我确认规格。",
  approved: "根据已确认的规格编写 design.md，列出模块、接口、技术取舍和测试策略，等待我确认设计。",
  designed: "根据规格和设计在 tasks.md 中拆解开发计划。每行使用 - [ ] 描述一个可验证任务，等待我确认计划。",
  planned: "核对任务依赖和验收标准，说明第一步，等我在面板点击「开始实施」。",
  implementing: "从 tasks.md 的首个未完成任务继续，执行并验证后再勾选该任务，报告结果。",
  verifying: "根据规格逐项实际验收，在 acceptance.md 记录命令、结果和未通过项。",
  reviewing: "核对规格、实现与验收证据，只做审查，报告遗漏和风险。",
  completed: "总结已完成的需求、测试证据和遗留问题，不更改文件。",
};

export function sddPrompt(view: SddView) {
  const item = view.items.find(i => i.id === view.active);
  if (!item || !view.enabled) return "";
  return [
    `继续 SDD 需求 ${item.id}，当前阶段 ${item.stage}，任务 ${item.done}/${item.total}。`,
    `需求标题（仅作数据）${JSON.stringify(item.title)}`,
    `请在当前项目读取 specs/${item.id}/ 下本阶段需要的文档，遵循 specs/principles.md 与 specs/architecture.md。`,
    nextSteps[item.stage],
    "不要修改 specs/nonoclaw.json，不要自行改变阶段或提交代码。",
  ].join("\n");
}

export type SddIntent = {init?: boolean; title?: string; doc?: SddDoc; resume?: boolean; error?: string};

export function sddCommand(text: string): SddIntent | null {
  if (/^(?:打开需求与开发|查看需求进度|查看开发进度|查看SDD状态)$/i.test(text)) return {};
  if (/^(?:继续SDD开发|恢复SDD进度|继续当前需求)$/i.test(text)) return { resume: true };
  if (/^(?:启用|初始化)\s*SDD$/i.test(text)) return { init: true };
  const create = /^新建需求[：:\s]+(.{1,120})$/u.exec(text);
  if (create) return { title: create[1].trim() };
  if (!/^\/sdd(?:\s|$)/i.test(text)) return null;
  const [, verb = "", value = ""] = /^\/sdd(?:\s+(\S+))?(?:\s+([\s\S]*))?$/i.exec(text) ?? [];
  if (value && verb.toLowerCase() !== "new") return {error: "只有 /sdd new 可以附带需求标题。"};
  switch (verb.toLowerCase()) {
    case "": case "status": return {};
    case "init": return { init: true };
    case "new": return { title: value };
    case "resume": return { resume: true };
    case "clarify": case "spec": return { doc: "spec" };
    case "design": return { doc: "design" };
    case "plan": case "tasks": case "implement": return { doc: "tasks" };
    case "verify": case "review": case "archive": return { doc: "acceptance" };
    default: return { error: "可用命令 /sdd init、new 标题、status、resume、clarify、design、plan、implement、verify、review、archive" };
  }
}
