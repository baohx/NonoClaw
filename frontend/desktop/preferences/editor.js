"use strict";
document.documentElement.classList.toggle(
  "light",
  new URLSearchParams(location.search).get("theme") === "light",
);
const $ = (selector) => document.querySelector(selector);
const groups = {
  对话与模型: "models maxTurns maxTokens thinking promptProfile",
  上下文与压缩:
    "autoCompact compactThreshold compactModel compactMaxTokens tokenMode contextBudget",
  工具与技能:
    "toolAutoSelectTopK coreTools skillDisclosure autoSelectMcp mcpNoMatchPolicy mcpSafeTools",
  "MCP 与扩展": "mcpServers hooks jev",
  权限与记忆: "permissions localHistoryRedaction dreamEnabled dreamIdleMinutes",
  文档与媒体: "docModel attachmentConverter videoModels",
  网络与计费: "proxy proxyMode providerBilling",
  运行环境: "env executables vm",
  兼容设置: "model contextWindow charsPerToken skillIndexMaxTokens autoSelectMcpTopK",
};
const titles = {
  model: "默认模型（优先于模型列表中的 default）",
  models: "模型列表",
  maxTokens: "每轮最大输出",
  maxTurns: "最大轮数",
  thinking: "思考设置",
  promptProfile: "提示词方案（聊天框手动选择优先）",
  autoCompact: "自动压缩",
  compactThreshold: "压缩阈值",
  compactModel: "摘要模型（优先于 compact 角色）",
  compactMaxTokens: "摘要输出上限",
  contextWindow: "上下文窗口",
  charsPerToken: "每 token 字符数",
  tokenMode: "预算方案",
  contextBudget: "分区预算",
  coreTools: "常驻工具",
  toolAutoSelectTopK: "工具筛选上限",
  skillDisclosure: "技能展示",
  skillIndexMaxTokens: "旧版技能索引上限（contextBudget.skillIndexTokens 优先）",
  autoSelectMcp: "自动筛选 MCP",
  autoSelectMcpTopK: "旧版 MCP 上限（Lean 忽略）",
  mcpNoMatchPolicy: "无匹配时策略",
  mcpSafeTools: "安全工具",
  mcpServers: "MCP 服务",
  hooks: "事件钩子",
  jev: "决策模型",
  permissions: "工具权限",
  localHistoryRedaction: "本地历史脱敏",
  dreamEnabled: "自动整理记忆",
  dreamIdleMinutes: "空闲分钟数",
  docModel: "文档模型（优先于 doc 角色）",
  attachmentConverter: "附件转换器",
  videoModels: "视频模型",
  proxy: "代理地址",
  proxyMode: "代理模式",
  providerBilling: "服务商计费",
  env: "环境变量",
  executables: "工具链路径",
  vm: "虚拟机（全局生效，命令行 --settings 可覆盖）",
};
const choices = {
  tokenMode: ["standard", "ultra"],
  promptProfile: ["lean", "full", "minimal", "ultra"],
  skillDisclosure: ["all", "index", "search"],
  mcpNoMatchPolicy: ["none", "safe", "all"],
  proxyMode: ["auto", "on", "off"],
  attachmentConverter: ["auto", "markitdown", "legacy"],
  "vm.backend": ["firecracker", "qemu"],
  "vm.workspaceMode": ["shared", "isolated"],
  "vm.defaultExecution": ["vm", "host"],
};
const hints = {
  model: "旧配置优先于模型列表中的 default。建议只为一个对话模型开启 default。",
  models: "用 default 指定默认对话模型。profile 可填项目 .nonoclaw/agents/ 下的文件名，不含 .md。留空使用普通对话。",
  contextWindow: "仅在模型未声明 contextWindow 时使用。建议在模型列表中分别填写。",
  charsPerToken: "估算 token 时每个 token 对应的字符数。模型值优先，全局未设置时为 4。",
  thinking: "全局生效，只适合支持该选项的接口。混用模型时建议留空。关闭表示不发送 thinking 参数。",
  promptProfile: "minimal 仅保留身份、安全与任务完成指令，不切换预算。聊天框手动选择的模式优先。",
  contextBudget: "每项单位为估算 token。输入框显示标准与 Ultra 的内置值。仅填写要覆盖的项，手动值会影响两种预算。",
  skillDisclosure: "search 按需查找，index 列出技能名称，all 加入技能说明。Lean 和 Ultra 默认 search，Full 配标准预算默认 index。",
  coreTools: "建议留空。填写会替换当前模式的常驻列表，ToolSearch 始终保留。删除整个选项可恢复默认。",
  skillIndexMaxTokens: "仅在 contextBudget.skillIndexTokens 未设置时生效。建议改用分区预算。",
  autoSelectMcpTopK: "仅在非 Lean 模式且未设置 toolAutoSelectTopK 时生效。新上限也影响 Lean，不能直接等值迁移。",
  mcpSafeTools: "启用自动筛选且无匹配时策略为 safe 时，列出要展示的完整工具名，例如 mcp__docs__search。不会授予执行权限。",
};
let budgets,
  schema,
  descriptions,
  draft,
  revision,
  dirty = false,
  current = Object.keys(groups)[0],
  raw = false;
const expanded = new Set();
const fields = $("#fields");
function message(text, error = false) {
  $("#status").textContent = text;
  $("#status").classList.toggle("error", error);
}
function changed(value = true) {
  dirty = value;
  $("#save").disabled = !dirty;
  window.preferences.dirty(value);
  if (value) message("有未保存的修改");
}
function el(parent, tag, text, cls) {
  const node = document.createElement(tag);
  if (text != null) node.textContent = text;
  if (cls) node.className = cls;
  parent.append(node);
  return node;
}
function button(parent, title, action) {
  const b = el(parent, "button", title);
  b.onclick = action;
  return b;
}
function decode(text) {
  return JSON.parse(text, (_, v) => {
    if (
      typeof v === "number" &&
      (!Number.isFinite(v) || (Number.isInteger(v) && !Number.isSafeInteger(v)))
    )
      throw Error("数字超出安全范围，请使用文本编辑器修改。");
    return v;
  });
}
function parse(text) {
  const data = decode(text);
  if (!data || typeof data !== "object" || Array.isArray(data))
    throw Error("根节点必须为 JSON 对象");
  return data;
}
function resolve(spec) {
  if (spec?.$ref)
    return resolve(schema.definitions[spec.$ref.split("/").pop()]);
  if (spec?.anyOf) {
    const valid = spec.anyOf.filter((s) => s.type !== "null");
    if (valid.length === 1) return resolve(valid[0]);
  }
  return spec || {};
}
function typeOf(spec) {
  return Array.isArray(spec.type)
    ? spec.type.find((t) => t !== "null")
    : spec.type;
}
function refresh() {
  const y = fields.scrollTop;
  changed();
  render();
  fields.scrollTop = y;
}
function valid() {
  const bad = fields.querySelector(":invalid");
  if (!bad) return true;
  bad.reportValidity();
  message("请先修正输入内容", true);
  return false;
}
function field(parent, obj, key, spec, path, required = false) {
  spec = resolve(spec);
  const exists = Object.hasOwn(obj, key);
  const value = exists ? obj[key] : undefined;
  let type = typeOf(spec);
  const label =
    path === key && Object.hasOwn(titles, key) ? titles[key] : String(key);
  const top = path === key;
  const row = el(parent, "div", null, "row");
  const name = el(row, "span", label + (required ? " *" : ""));
  name.title = spec.description || path;
  if (top && label !== key) el(name, "code", "  " + key);
  const mutate = (val) => {
    obj[key] = val;
    changed();
  };
  const remove = () => {
    if (!valid()) return;
    if (Array.isArray(obj)) obj.splice(key, 1);
    else delete obj[key];
    refresh();
  };
  const expandable = type === "object" || type === "array";
  if (spec.anyOf && path === "docModel") {
    if (value == null) {
      button(row, "关联模型", () => {
        mutate("");
        refresh();
      });
      button(row, "独立配置", () => {
        mutate({});
        refresh();
      });
      return;
    }
    spec = resolve(
      spec.anyOf.find((s) =>
        typeof value === "string" ? s.type === "string" : s.$ref,
      ),
    );
    type = typeOf(spec);
  }
  if ((expandable || type === "object") && value == null) {
    el(row, "small", "未设置");
    button(row, "配置", () => {
      if (valid()) {
        mutate(type === "array" ? [] : {});
        expanded.add(path);
        refresh();
      }
    });
    return;
  }
  if ((type === "object" || type === "array") && typeof value === "object") {
    if (!required) button(row, "移除", remove);
    const box = el(parent, "details");
    const count = Object.keys(value).length;
    el(
      box,
      "summary",
      Array.isArray(obj)
        ? value.label || value.name || "新条目"
        : count + " 项已配置",
    );
    box.open = expanded.has(path) || !!$("#search").value;
    box.ontoggle = () => {
      if (box.isConnected)
        box.open ? expanded.add(path) : expanded.delete(path);
    };
    if (type === "array") {
      value.forEach((_, i) => field(box, value, i, spec.items, path + "." + i));
      button(box, "＋ 新增", () => {
        if (!valid()) return;
        expanded.add(path + "." + value.length);
        value.push(typeOf(resolve(spec.items)) === "object" ? {} : "");
        refresh();
      });
    } else {
      const props = spec.properties || {};
      for (const k of new Set([...Object.keys(props), ...Object.keys(value)])) {
        field(
          box,
          value,
          k,
          Object.hasOwn(props, k) ? props[k] : spec.additionalProperties,
          path + "." + k,
          spec.required?.includes(k),
        );
      }
      if (spec.additionalProperties) {
        const add = el(box, "div", null, "add");
        const input = el(add, "input");
        input.placeholder = "新增名称";
        button(add, "添加", () => {
          const k = input.value.trim();
          if (
            !k ||
            Object.hasOwn(value, k) ||
            ["__proto__", "constructor", "prototype"].includes(k)
          )
            return message("请输入未使用的名称", true);
          if (!valid()) return;
          value[k] =
            typeOf(resolve(spec.additionalProperties)) === "object" ? {} : "";
          expanded.add(path + "." + k);
          refresh();
        });
      }
    }
    return;
  }
  if (path === "thinking") {
    const select = el(row, "select");
    select.ariaLabel = path;
    for (const [key, label] of [["", "跟随模型"], ["off", "关闭"], ["adaptive", "自适应"], ["enabled", "固定预算"]])
      select.add(new Option(label, key));
    const fixed = value?.budget_tokens != null;
    select.value = value == null ? "" : value === false ? "off" : fixed ? "enabled" : "adaptive";
    select.onchange = () => {
      if (!select.value) delete obj[key];
      else obj[key] = select.value === "enabled" ? { type: "enabled", budget_tokens: 4096 } : select.value === "adaptive";
      refresh();
    };
    if (fixed) {
      const input = el(row, "input");
      input.type = "number";
      input.ariaLabel = "thinking.budget_tokens";
      input.min = 1;
      input.max = 4294967295;
      input.required = true;
      input.value = value.budget_tokens;
      input.oninput = () => mutate({ type: "enabled", budget_tokens: input.valueAsNumber });
    }
    return;
  }
  const options =
    choices[path] || (type === "boolean" ? ["true", "false"] : null);
  if (options) {
    const select = el(row, "select");
    select.ariaLabel = path;
    const unset = path === "promptProfile"
      ? "未设置（标准预算用 Lean，Ultra 预算用 Ultra）"
      : "未设置";
    select.add(new Option(unset, ""));
    for (const item of new Set([
      ...options,
      ...(value == null ? [] : [String(value)]),
    ]))
      select.add(
        new Option(
          item === "true" ? "开启" : item === "false" ? "关闭" : item,
          item,
        ),
      );
    select.value = value == null ? "" : String(value);
    select.onchange = () => {
      if (!select.value) {
        delete obj[key];
        changed();
      } else
        mutate(type === "boolean" ? select.value === "true" : select.value);
    };
    return;
  }
  if (type === "string" || type === "integer") {
    const secret =
      /api(key|secret)|password|(^|\.)(env|headers)(\.|$)|^proxy$|secret|credential/i.test(
        path,
      );
    const input = el(row, "input");
    input.type = secret ? "password" : type === "integer" ? "number" : "text";
    input.ariaLabel = path;
    input.autocomplete = "off";
    input.spellcheck = false;
    input.value = value ?? "";
    input.placeholder = required ? "必填" : "未设置";
    if (path.startsWith("contextBudget.") && budgets?.standard[key] != null)
      input.placeholder = "标准 " + budgets.standard[key] + " / Ultra " + budgets.ultra[key];
    if (path.endsWith(".profile") && path.startsWith("models."))
      input.placeholder = "可选，例如 reviewer（不含 .md）";
    if (type === "integer") {
      input.min = spec.minimum ?? 0;
      input.max =
        spec.format === "uint32" ? 4294967295 : Number.MAX_SAFE_INTEGER;
    }
    input.oninput = () => {
      if (type === "integer" && !input.value) {
        delete obj[key];
        changed();
        return;
      }
      mutate(type === "integer" ? input.valueAsNumber : input.value);
    };
    if (secret)
      button(row, "显示", (e) => {
        input.type = input.type === "text" ? "password" : "text";
        e.target.textContent = input.type === "password" ? "显示" : "隐藏";
      });
  } else {
    const area = el(parent, "textarea");
    area.ariaLabel = path;
    area.spellcheck = false;
    area.placeholder = "JSON · 未设置";
    area.value = exists ? JSON.stringify(value, null, 2) : "";
    area.oninput = () => {
      area.setCustomValidity("");
      if (!area.value.trim()) {
        delete obj[key];
        changed();
        return;
      }
      try {
        mutate(decode(area.value));
      } catch {
        area.setCustomValidity("JSON 格式错误");
        changed();
      }
    };
  }
  if (!required) button(row, "重置", remove);
}
function render() {
  const search = $("#search").value.toLowerCase().trim();
  $("h1").textContent = raw ? "原始 JSON" : search ? "搜索结果" : current;
  $("#json").textContent = raw ? "返回表单" : "编辑 JSON";
  $("#search").disabled = raw;
  $("nav").replaceChildren();
  for (const group of Object.keys(groups)) {
    const b = button($("nav"), group, () => {
      if (!valid()) return;
      current = group;
      $("#search").value = "";
      render();
      fields.scrollTop = 0;
    });
    b.disabled = raw;
    b.classList.toggle("active", !raw && !search && current === group);
  }
  fields.replaceChildren();
  if (raw) {
    el(fields, "small", "此视图包含明文密钥，请勿分享或截图。");
    const area = el(fields, "textarea");
    area.id = "raw";
    area.spellcheck = false;
    area.value = JSON.stringify(draft, null, 2);
    area.oninput = () => changed();
    return;
  }
  const keys = search
    ? Object.keys(schema.properties)
    : groups[current].split(" ");
  for (const key of keys) {
    if (!search && current === "兼容设置" && draft[key] == null) continue;
    const spec = schema.properties[key];
    if (
      search &&
      ![
        key,
        titles[key],
        descriptions[key],
        ...Object.keys(resolve(spec).properties || {}),
      ]
        .join(" ")
        .toLowerCase()
        .includes(search)
    )
      continue;
    const section = el(fields, "section");
    field(section, draft, key, spec, key);
    el(section, "small", hints[key] || descriptions[key] || "");
  }
  if (!fields.children.length)
    el(fields, "small", !search && current === "兼容设置" ? "当前没有使用兼容项。可通过搜索查看旧字段。" : "没有找到匹配项");
}
async function load() {
  try {
    const data = await window.preferences.load();
    schema = data.schema;
    budgets = data.budgets;
    revision = data.revision;
    descriptions = Object.fromEntries(
      data.reference.map((r) => [r.name, r.description]),
    );
    const rest = Object.keys(schema.properties).filter(
      (k) => !Object.values(groups).join(" ").split(" ").includes(k),
    );
    if (rest.length) groups["其他"] = rest.join(" ");
    $("#file").textContent = data.file;
    try {
      draft = parse(data.text);
    } catch {
      draft = {};
      raw = true;
      changed(false);
      render();
      $("#raw").value = data.text;
      message("配置格式或数字范围有误，请修正后保存。", true);
      return;
    }
    raw = false;
    changed(false);
    render();
    message("未设置的选项沿用默认值。项目配置可覆盖全局设置。");
  } catch (e) {
    message("无法载入配置，原文件已保留。" + e.message, true);
  }
}
$("#reload").onclick = () => {
  if (!dirty || confirm("放弃修改，重新载入磁盘配置？")) load();
};
$("#json").onclick = () => {
  if (!schema || !valid()) return;
  try {
    if (raw) draft = parse($("#raw").value);
    raw = !raw;
    render();
  } catch (e) {
    message(e.message, true);
  }
};
$("#search").oninput = () => {
  if (schema && valid()) render();
};
$("#save").onclick = async () => {
  if (!valid()) return;
  try {
    if (raw) draft = parse($("#raw").value);
    const next = await window.preferences.save(
      JSON.stringify(draft, null, 2) + "\n",
      revision,
    );
    if (next) {
      revision = next.revision;
      changed(false);
      message(["已保存 · 重启 NonoClaw 后全部生效", ...next.info].join(" · "));
    }
  } catch (e) {
    message(e.message, true);
  }
};
document.addEventListener("keydown", (e) => {
  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
    e.preventDefault();
    $("#save").click();
  }
});
load();
