import { useState } from "react";
import { useStore } from "../store";
import type { ClientMsg, ProjectInfo, ProviderBalance, ToolInfo } from "../types";
import { gitSource, gitStatus } from "./GitPane";
import TechnicalTrace from "./TechnicalTrace";
import ContextXray from "./ContextXray";
import TrajectoryReplay from "./TrajectoryReplay";

interface Props {
  info: ProjectInfo | null;
  onOpen: (path: string, forceCode: boolean) => void;
  onRefresh: () => void;
  onTrajectoryOpen: () => void;
  send: (msg: ClientMsg) => void;
}

const DEFAULT_OPEN = new Set<string>();

/** True when the source string points to an on-disk file (not a bundled:… identifier). */
function isFsPath(source: string): boolean {
  return source.startsWith("/") || source.startsWith("~") || source.startsWith(".");
}

export default function InsightRail({ info, onOpen, onRefresh, onTrajectoryOpen, send }: Props) {
  const [open, setOpen] = useState<Set<string>>(DEFAULT_OPEN);
  const refreshing = useStore((s) => s.insightRefreshing);
  const toggle = (id: string) => {
    if (id === "trajectory" && !open.has(id)) onTrajectoryOpen();
    setOpen((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const tools = info?.tools ?? [];
  const diagnostics = info?.config_diagnostics ?? [];
  const builtin = tools.filter((t) => t.kind === "builtin");
  const mcpTools = tools.filter((t) => t.kind === "mcp");

  return (
    <>
      <div className="filetree__head">
        <span className="filetree__root">
          <span className="filetree__rootmark">◆</span>
          insight
        </span>
        <span className="filetree__actions">
          <button
            className="iconbtn"
            title={refreshing ? "Refreshing…" : "Refresh project info"}
            onClick={onRefresh}
            disabled={refreshing}
          >
            <span className={refreshing ? "spin" : undefined}>↻</span>
          </button>
        </span>
      </div>
      <TechnicalTrace />
      <RuntimeAuthority info={info} />
      <ExecutionLocation />
      <div className="acc">
        {!info && <div className="acc-empty">正在等待项目快照…</div>}
        <Section id="limits" label="上下文与压缩" count={null} open={open.has("limits")} onToggle={toggle}>
          <BudgetDetails info={info}/>
        </Section>
        <Section id="diagnostics" label="配置诊断" count={diagnostics.length} open={open.has("diagnostics")} onToggle={toggle}>
          {info && diagnostics.length === 0 && <div className="acc-empty">没有配置诊断</div>}
          {diagnostics.map((d,i) => <div className="insight-row" key={i}>
            <strong>{d.severity} · {d.field || d.code}</strong>
            <div>{d.message}</div><div>{d.suggestion}</div>
            <div className="insight-row__meta">{[d.source,d.related_source].filter(Boolean).join(" · ")}</div>
          </div>)}
        </Section>
        <Section
          id="xray"
          label="Context X-Ray"
          count={null}
          open={open.has("xray")}
          onToggle={toggle}
        >
          <ContextXray />
        </Section>
        <Section
          id="trajectory"
          label="Trajectory"
          count={null}
          open={open.has("trajectory")}
          onToggle={toggle}
        >
          <TrajectoryReplay />
        </Section>
        <Section
          id="tools"
          label="Tools"
          count={tools.length}
          open={open.has("tools")}
          onToggle={toggle}
        >
          {builtin.length > 0 && (
            <>
              <div className="acc-empty">built-in · {builtin.length}</div>
              {builtin.map((t) => (
                <ToolRow key={t.name} t={t} send={send} />
              ))}
            </>
          )}
          {mcpTools.length > 0 && (
            <>
              <div className="acc-empty" style={{ marginTop: 8 }}>
                mcp · {mcpTools.length}
              </div>
              {mcpTools.map((t) => (
                <ToolRow key={t.name} t={t} send={send} />
              ))}
            </>
          )}
          {tools.length === 0 && <div className="acc-empty">no tools registered</div>}
        </Section>

        <Section
          id="mcp"
          label="MCP servers"
          count={info?.mcp_servers.length ?? 0}
          open={open.has("mcp")}
          onToggle={toggle}
        >
          {(info?.mcp_servers.length ?? 0) === 0 ? (
            <div className="acc-empty">
              当前没有配置服务 · settings.json <code>mcpServers</code> or --mcp-config
            </div>
          ) : (
            info?.mcp_servers.map((s) => (
              <div
                key={s.name}
                className="insight-row"
                title={`${s.name} — $ ${s.command}${s.config_source ? ` (src: ${s.config_source})` : ""} — ${s.tool_count} tool${s.tool_count === 1 ? "" : "s"}, ${s.connected ? "connected" : "disconnected"}`}
              >
                <div className="insight-row__top">
                  <span className={`dot ${s.connected ? "on" : "bad"}`} />
                  <span className="insight-row__name">{s.name}</span>
                  <span className="tag">{s.connected ? "已注册" : "未注册"} · {s.tool_count} tool{s.tool_count === 1 ? "" : "s"}</span>
                </div>
                <div className="insight-row__meta">$ {s.command}</div>
                {s.config_source && (
                  <div className="insight-row__meta">src: {s.config_source}</div>
                )}
              </div>
            ))
          )}
        </Section>

        <ModelsSection open={open.has("models")} onToggle={() => toggle("models")} send={send} />

        <Section id="wiki" label="全局知识库" count={info?.wiki_pages ?? null} open={open.has("wiki")} onToggle={toggle}>
          <div className="insight-row">统计带有效元数据的知识页，不含原始资料、目录和日志。项目记忆独立保存。</div>
        </Section>
        <Section
          id="cache"
          label="Cache"
          count={null}
          open={open.has("cache")}
          onToggle={toggle}
        >
          <CacheSection />
        </Section>

        <Section
          id="skills"
          label="Skills"
          count={info?.skills.length ?? 0}
          open={open.has("skills")}
          onToggle={toggle}
        >
          {(info?.skills.length ?? 0) === 0 ? (
            <div className="acc-empty">
              none — drop a <code>SKILL.md</code> in .nonoclaw/skills/&lt;name&gt;/
            </div>
          ) : (
            info?.skills.map((s) => {
              const canOpen = isFsPath(s.source);
              return (
              <button
                key={s.source}
                className="insight-row"
                disabled={!canOpen}
                onClick={canOpen ? (ev) => onOpen(s.source, ev.shiftKey) : undefined}
                title={canOpen ? `${s.description || s.name}\n${s.source} — click to open` : `${s.description || s.name}\n${s.source} (bundled — cannot open)`}
              >
                <div className="insight-row__top">
                  <span className="tag">/{s.name}</span>
                  <span className="insight-row__name" title={s.description || s.name}>{s.description || s.name}</span>
                </div>
                <div className="insight-row__meta">{s.source}</div>
              </button>
              );
            })
          )}
        </Section>

        <Section
          id="plugins"
          label="Plugins"
          count={info?.plugins.length ?? 0}
          open={open.has("plugins")}
          onToggle={toggle}
        >
          {(info?.plugins.length ?? 0) === 0 ? (
            <div className="acc-empty">none installed — nonoclaw --plugin-add &lt;src&gt;</div>
          ) : (
            info?.plugins.map((p) => (
              <button
                key={p.dir}
                className="insight-row"
                onClick={(ev) => onOpen(p.dir, ev.shiftKey)}
                title={`${p.name} — ${p.skill_count} skill${p.skill_count === 1 ? "" : "s"}\n${p.dir} — click to open`}
              >
                <div className="insight-row__top">
                  <span className="tag">{p.skill_count} skill{p.skill_count === 1 ? "" : "s"}</span>
                  <span className="insight-row__name" title={p.name}>{p.name}</span>
                </div>
                <div className="insight-row__meta">{p.dir}</div>
              </button>
            ))
          )}
        </Section>

        <Section
          id="extension-diagnostics"
          label="扩展诊断与来源"
          count={info?.extension_diagnostics.length ?? 0}
          open={open.has("extension-diagnostics")}
          onToggle={toggle}
        >
          {(info?.extension_diagnostics.length ?? 0) === 0 ? (
            <div className="acc-empty">no extension conflicts or load failures</div>
          ) : (
            info?.extension_diagnostics.map((diagnostic, index) => (
              <div
                className="insight-row"
                key={`${diagnostic.code}-${diagnostic.source}-${index}`}
                title={`${diagnostic.name ?? diagnostic.code} (${diagnostic.kind})\n${diagnostic.message}\nfix: ${diagnostic.suggestion}`}
              >
                <div className="insight-row__top">
                  <span className={`dot ${diagnostic.severity === "error" ? "bad" : "off"}`} />
                  <span className="tag">{diagnostic.kind}</span>
                  <span className="insight-row__name">{diagnostic.name ?? diagnostic.code}</span>
                </div>
                <div className="insight-row__meta">{diagnostic.message}</div>
                <div className="insight-row__meta">fix: {diagnostic.suggestion}</div>
              </div>
            ))
          )}
          {(info?.extensions.length ?? 0) > 0 && (
            <div className="acc-empty" style={{ marginTop: 8 }}>
              扩展来源与实际加载状态
              {info?.extensions.map((item,i) => <div key={i} className="insight-row">
                <strong>{item.kind} · {item.name} · {item.status}</strong>
                <div title={item.source} className="insight-row__meta">{item.source}</div>
                {item.shadowed_by && <div>被 {item.shadowed_by} 覆盖</div>}
              </div>)}
            </div>
          )}
        </Section>

        <Section
          id="hooks"
          label="Hooks"
          count={info?.hooks.length ?? 0}
          open={open.has("hooks")}
          onToggle={toggle}
        >
          <HooksSection configured={info?.hooks ?? []} />
        </Section>

        <Section
          id="facts"
          label="项目记忆 · Facts"
          count={info?.facts.length ?? 0}
          open={open.has("facts")}
          onToggle={toggle}
        >
          {(info?.facts.length ?? 0) === 0 ? (
            <div className="acc-empty">none — facts land in .nonoclaw/memory/facts/</div>
          ) : (
            info?.facts.map((f) => (
              <button
                key={f.path}
                className="insight-row"
                onClick={(ev) => onOpen(f.path, ev.shiftKey)}
                title={`${f.path} — click to open`}
              >
                <div className="insight-row__top">
                  <span className="tag">{f.fact_type}</span>
                  <span className="insight-row__name" title={f.title || f.name}>{f.title || f.name}</span>
                </div>
                <div className="insight-row__meta" title={`importance ${f.importance} · confidence ${f.confidence} · ${f.path}`}>
                  imp {f.importance.toFixed(2)} · conf {f.confidence.toFixed(2)}
                </div>
              </button>
            ))
          )}
        </Section>

        <Section
          id="beads"
          label="Active beads"
          count={info?.beads.length ?? 0}
          open={open.has("beads")}
          onToggle={toggle}
        >
          {(info?.beads.length ?? 0) === 0 ? (
            <div className="acc-empty">none — beads land in .nonoclaw/memory/beads/</div>
          ) : (
            info?.beads.map((b) => (
              <button
                key={b.path}
                className="insight-row"
                onClick={(ev) => onOpen(b.path, ev.shiftKey)}
                title={`${b.path} — click to open`}
              >
                <div className="insight-row__top">
                  <span className="tag">{b.status}</span>
                  <span className="insight-row__name" title={b.title}>{b.title}</span>
                </div>
                <div className="insight-row__meta" title={`status ${b.status} · priority ${b.priority} · ${b.path}`}>priority {b.priority}</div>
              </button>
            ))
          )}
        </Section>

        <Section
          id="docs"
          label="Docs & config"
          count={(info?.docs.length ?? 0) + (info?.settings.length ?? 0)}
          open={open.has("docs")}
          onToggle={toggle}
        >
          <PathRows label="docs" layers={info?.docs ?? []} onOpen={onOpen} />
          <PathRows label="config" layers={info?.settings ?? []} onOpen={onOpen} />
          <ConfigRef items={info?.config_reference ?? []} />
        </Section>

        <Section id="cli" label="CLI reference" count={info?.cli_reference.length ?? 0} open={open.has("cli")} onToggle={toggle}>
          <CliRef items={info?.cli_reference ?? []} />
        </Section>

        <Section
          id="system"
          label="System"
          count={info?.system.entries.length ?? 0}
          open={open.has("system")}
          onToggle={toggle}
        >
          <SystemSection info={info} />
        </Section>

        <Section
          id="project"
          label="Project"
          count={null}
          open={open.has("project")}
          onToggle={toggle}
        >
          <ProjectKv info={info} />
        </Section>
      </div>
    </>
  );
}

// ── Accordion section wrapper ──────────────────────────────────────────────

function Section({
  id,
  label,
  count,
  open,
  onToggle,
  headerExtra,
  children,
}: {
  id: string;
  label: string;
  count: number | null;
  open: boolean;
  onToggle: (id: string) => void;
  /** Optional inline control rendered in the section header row. */
  headerExtra?: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <div className="acc-section">
      <div className="section-heading"><button className="acc-head" aria-expanded={open} onClick={() => onToggle(id)}>
        <span className="acc-head__caret">{open ? "▾" : "▸"}</span>
        <span className="acc-head__label">{label}</span>
        {count !== null && (
          <span className={`acc-head__count${count === 0 ? " zero" : ""}`}>{count}</span>
        )}
        </button>
        {headerExtra && (
          <span className="acc-head__extra" onClick={(e) => e.stopPropagation()}>
            {headerExtra}
          </span>
        )}
      </div>
      {open && <div className="acc-body">{children}</div>}
    </div>
  );
}

// ── Rows ────────────────────────────────────────────────────────────────────

function ToolRow({ t, send }: { t: ToolInfo; send: (msg: ClientMsg) => void }) {
  const [open, setOpen] = useState(false);
  const [requested, setRequested] = useState(false);
  const props = schemaProps(t.input_schema);
  const required = schemaRequired(t.input_schema);
  const toggleOpen = () => {
    setOpen((current) => {
      const next = !current;
      if (next && !t.schema_loaded && !requested) {
        setRequested(true);
        send({ type: "tool_schema", name: t.name });
      }
      return next;
    });
  };
  return (
    <div
      className="insight-row insight-row--tool"
      title={open ? t.prompt_preview : `${t.prompt_preview}\n— click to view parameters`}
      onClick={toggleOpen}
    >
      <div className="insight-row__top">
        <span className={`tag ${t.kind}`}>{t.kind}</span>
        <span className="insight-row__name">{t.name}</span>
        <span className={`tag ${t.read_only ? "ro" : "write"}`}>{t.read_only ? "RO" : "✎"}</span>
        <span className="acc-head__caret">{open ? "▾" : "▸"}</span>
      </div>
      {t.description && !open && <div className="insight-row__meta">{t.description}</div>}
      {open && (
        <div className="schema">
          {t.prompt_preview && t.prompt_preview !== "[tool prompt hidden]" && (
            <>
              <div className="schema__label">prompt</div>
              <div className="schema__prompt">{t.prompt_preview}</div>
            </>
          )}
          <div className="schema__label">parameters</div>
          {!t.schema_loaded ? (
            <div className="schema__none">loading schema…</div>
          ) : props.length === 0 ? (
            <div className="schema__none">no parameters</div>
          ) : (
            props.map(([name, def]) => (
              <SchemaProp key={name} name={name} def={def} req={required.includes(name)} />
            ))
          )}
        </div>
      )}
    </div>
  );
}

function schemaProps(s: Record<string, unknown>): [string, Record<string, unknown>][] {
  const p = s?.properties;
  return p && typeof p === "object" ? Object.entries(p as object) : [];
}
function schemaRequired(s: Record<string, unknown>): string[] {
  return Array.isArray(s?.required) ? (s.required as string[]) : [];
}

function SchemaProp({
  name,
  def,
  req,
}: {
  name: string;
  def: Record<string, unknown>;
  req: boolean;
}) {
  const rawType = def.type;
  const type = Array.isArray(rawType)
    ? rawType.join("|")
    : typeof rawType === "string"
    ? rawType
    : Array.isArray(def.enum)
    ? "enum"
    : "any";
  const desc = typeof def.description === "string" ? def.description : "";
  return (
    <div className="schema__prop">
      <div className="schema__head">
        <span className="schema__name">
          {name}
          {req && <span className="schema__req">*</span>}
        </span>
        <span className="schema__type">{type}</span>
      </div>
      {desc && <div className="schema__desc">{desc}</div>}
    </div>
  );
}

function PathRows({
  label,
  layers,
  onOpen,
}: {
  label: string;
  layers: { label: string; path: string; exists: boolean }[];
  onOpen: (path: string, forceCode: boolean) => void;
}) {
  if (layers.length === 0) return null;
  return (
    <>
      <div className="acc-empty" style={{ marginTop: 6 }}>
        {label}
      </div>
      {layers.map((l) => (
        <button
          key={l.path}
          className="insight-row"
          onClick={(ev) => onOpen(l.path, ev.shiftKey)}
          title={`${l.path} — click to open · shift for VS Code`}
        >
          <div className="insight-row__top">
            <span className={`dot ${l.exists ? "on" : "off"}`} />
            <span className="insight-row__name">{l.label}</span>
          </div>
          <div className="insight-row__meta">{l.path}</div>
        </button>
      ))}
    </>
  );
}

// ── Hooks: configured list + lifecycle reference ───────────────────────────

const HOOK_TYPES: { name: string; when: string; deny: boolean; match: boolean }[] = [
  { name: "PreToolUse", when: "before a tool runs", deny: true, match: true },
  { name: "PostToolUse", when: "after a tool succeeds", deny: false, match: true },
  { name: "PostToolUseFailure", when: "after a tool fails", deny: false, match: true },
  { name: "Notification", when: "runtime notification", deny: false, match: false },
  { name: "UserPromptSubmit", when: "user sends a prompt", deny: false, match: false },
  { name: "SessionStart", when: "session begins", deny: false, match: false },
  { name: "SessionEnd", when: "session ends", deny: false, match: false },
  { name: "Stop", when: "main run stops", deny: false, match: false },
  { name: "SubagentStart", when: "a subagent begins", deny: false, match: false },
  { name: "SubagentStop", when: "a subagent finishes", deny: false, match: false },
  { name: "PreCompact", when: "before compaction", deny: false, match: false },
  { name: "PostCompact", when: "after compaction", deny: false, match: false },
];

function HooksSection({ configured }: { configured: { hook_type: string; matcher: string; command: string }[] }) {
  return (
    <>
      {configured.length > 0 ? (
        <>
          <div className="acc-empty">configured · {configured.length}</div>
          {configured.map((h, i) => (
            <div className="insight-row" key={i}>
              <div className="insight-row__top">
                <span className="tag mcp">{h.hook_type}</span>
                {h.matcher && <span className="tag">{h.matcher}</span>}
              </div>
              <div className="insight-row__meta">$ {h.command}</div>
            </div>
          ))}
        </>
      ) : (
        <div className="acc-empty">none configured — create .nonoclaw/hooks.json (clickable in Docs & config)</div>
      )}

      <div className="schema__label" style={{ marginTop: 10 }}>hook types · {HOOK_TYPES.length}</div>
      {HOOK_TYPES.map((t) => (
        <div className="cli-ref__flag" key={t.name}>
          <span className="cli-ref__name">{t.name}</span>
          <span className="cli-ref__desc">
            {t.when}
            {t.deny && <span className="tag ro" style={{ marginLeft: 6 }}>can deny</span>}
            {t.match && <span className="tag" style={{ marginLeft: 6 }}>matcher</span>}
          </span>
        </div>
      ))}

      <div className="schema__label" style={{ marginTop: 10 }}>config</div>
      <div className="cli-ref__ex">
{`// ~/.nonoclaw/hooks.json or <cwd>/.nonoclaw/hooks.json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "Bash*", "command": "scripts/guard.sh" }
    ],
    "PostToolUse": [
      { "matcher": "*", "command": "notify-send", "args": ["done"] }
    ],
    "UserPromptSubmit": [
      { "command": "scripts/log-prompt.sh" }
    ]
  }
}`}
      </div>
      <div className="acc-empty" style={{ marginTop: 8, lineHeight: 1.6 }}>
        matcher: <code>*</code> = all · <code>Bash*</code> = prefix · else exact (tool hooks only).<br />
        each command receives a <b>JSON context on stdin</b> (tool: tool_name+tool_input · prompt: prompt · compact: removed/kept/tokens).<br />
        <b>only PreToolUse</b> can block — non-zero exit denies the call.
      </div>
    </>
  );
}

// ── Models section ──────────────────────────────────────────────────────────

function ModelsSection({ open, onToggle, send }: { open: boolean; onToggle: () => void; send: (msg: ClientMsg) => void }) {
  const models = useStore((s) => s.availableModels);
  const active = useStore((s) => s.model);
  const health = useStore((s) => s.modelsHealth);
  const checking = useStore((s) => s.modelsHealthChecking);
  const balancesChecking = useStore((s) => s.providerBalancesChecking);
  const balancesFetchedAt = useStore((s) => s.providerBalancesFetchedAt);
  const projectInfo = useStore((s) => s.projectInfo);
  const balances = projectInfo?.provider_balances ?? [];
  const modelProviders = projectInfo?.model_providers ?? [];

  /** Map model name → provider from backend `billing::model_provider_map`. */
  const providerForModel = new Map<string, string>();
  for (const mp of modelProviders) providerForModel.set(mp.model, mp.provider);
  /** Map provider → balance summary. */
  const balanceMap = new Map<string, ProviderBalance>();
  for (const b of balances) balanceMap.set(b.provider, b);

  return (
    <Section id="models" label="Models" count={models.length} open={open} onToggle={onToggle}
      headerExtra={
        <span style={{ display: "inline-flex", gap: 5 }}>
          <button
            className="models-probe-btn"
            title="查询已配置供应商的余额或用量状态。首次查询使用短时缓存，之后点击可强制刷新。"
            disabled={balancesChecking}
            onClick={(e) => {
              e.stopPropagation();
              useStore.getState().beginProviderBalanceCheck();
              send({ type: "provider_balance_check", force: balancesFetchedAt !== null });
            }}
          >{balancesChecking ? "查余额中…" : balancesFetchedAt !== null ? "刷新余额" : "余额"}</button>
          <button
            className="models-probe-btn"
            title="对所有模型发送一次最多 256 输出 token 的探测请求，测连通性与延迟"
            disabled={checking}
            onClick={(e) => {
              e.stopPropagation();
              useStore.getState().beginModelsHealthCheck();
              send({ type: "models_health_check" });
            }}
          >{checking ? "测速中…" : "▶ 全部测速"}</button>
        </span>
      }
    >
      <div className="acc-body">
        {models.length === 0 && <div className="acc-empty">当前模型 · {active || projectInfo?.model || "—"}</div>}
        {models.map((m) => {
          const prov = providerForModel.get(m.name);
          const bal = prov ? balanceMap.get(prov) : undefined;
          const h = health[m.name];
          const isActive = m.name === active;
          const dotClass = h ? (h.ok ? "probe-ok" : "bad") : (checking ? "probe-pending" : "off");
          const dotTitle = h
              ? (h.ok ? `连通 · ${h.latency_ms}ms` : `失败 · ${h.error || "unknown"}`)
              : (checking ? "排队测速中…" : "未测速");
          return (
          <div key={m.name} className="insight-row">
            <div className="insight-row__top">
              <span className={`dot ${dotClass}`} title={dotTitle} />
              <span className="insight-row__name">{m.label || m.name}</span>
              {isActive && <span className="tag mcp">active</span>}
              {prov && <span className="tag">{prov}</span>}
              {h?.ok && <span className="tag" title={dotTitle}>{h.latency_ms}ms</span>}
              {h && !h.ok && h.error && (
                <span className="tag" style={{ color: "var(--rose)" }} title={h.error}>
                  {/^HTTP (\d+)/.exec(h.error)?.[1] ?? "fail"}
                </span>
              )}
            </div>
            <div className="insight-row__meta">{m.name}</div>
            {h && !h.ok && h.error && (
              <div className="insight-row__meta" style={{ color: "var(--rose)" }} title={h.error}>{h.error}</div>
            )}
            {bal?.ok && bal.summary && (
              <div className="insight-row__meta" style={{ color: "var(--clr-accent)", fontWeight: 500 }}>
                余额 {bal.summary}
              </div>
            )}
            {bal && !bal.ok && (
              <div className="insight-row__meta" style={{ color: "var(--rose)" }} title={bal.error || "余额查询失败"}>
                余额查询失败 · {bal.error || "unknown"}
              </div>
            )}
          </div>
          );
        })}
        {balances.length === 0 && models.length > 0 && (
          <div className="acc-empty">
            {balancesFetchedAt
              ? "余额暂不可用 · 可再次点击“余额”重试"
              : "余额未查询 · 点击“余额”按需获取"}
          </div>
        )}
      </div>
    </Section>
  );
}

// ── Cache hit-rate visualization ─────────────────────────────────────────────

function CacheSection() {
  const input = useStore((s) => s.inputTokens);
  const output = useStore((s) => s.outputTokens);
  const cacheRead = useStore((s) => s.cacheReadTokens);
  const cacheWrite = useStore((s) => s.cacheWriteTokens);

  if (input + output + cacheRead + cacheWrite === 0) {
    return (
      <div className="cache">
        <div className="cache__empty">
          No token data yet — run a query to see cache hit rate.
        </div>
      </div>
    );
  }

  // Cache hit-rate formula: Anthropic `input_tokens` EXCLUDES cache reads/writes
  // (they are sibling fields), so the billable base = input + cache_read + cache_write.
  // OpenAI `prompt_tokens` already includes cached tokens, but the frontend receives
  // Anthropic format from both paths (backend normalizes), so always sum.
  const base = input + cacheRead + cacheWrite;
  const hitRate = base > 0 ? (cacheRead / base) * 100 : 0;
  const fmt = (n: number) => n.toLocaleString();
  const seg = (n: number, cls: string) =>
    n > 0 ? <div className={`cache__seg ${cls}`} style={{ width: `${(n / base) * 100}%` }} /> : null;

  return (
    <div className="cache">
      <div className="cache__head">
        <span className="cache__head-label">session totals</span>
        <span className={`cache__pct${hitRate === 0 ? " zero" : ""}`}>
          {base ? hitRate.toFixed(1) + "% hit" : "—"}
        </span>
      </div>
      <div className="cache__bar">
        {seg(cacheRead, "cache__seg--hit")}
        {seg(cacheWrite, "cache__seg--write")}
        {seg(input, "cache__seg--miss")}
      </div>
      <div className="cache__legend">
        <span className="cache__legend-item">
          <i className="cache__legend-dot cache__legend-dot--hit" /> hit {fmt(cacheRead)}
        </span>
        <span className="cache__legend-item">
          <i className="cache__legend-dot cache__legend-dot--write" /> write {fmt(cacheWrite)}
        </span>
        <span className="cache__legend-item">
          <i className="cache__legend-dot cache__legend-dot--miss" /> miss {fmt(input)}
        </span>
      </div>
      <div className="insight-row__meta" style={{ marginTop: 2 }}>
        总计 {fmt(base + output)} · 输入 {fmt(base)} · 输出 {fmt(output)}
      </div>
    </div>
  );
}

// ── Generated CLI/config references ────────────────────────────────────────

type CliReferenceItem = ProjectInfo["cli_reference"][number];

const CLI_PRIMARY_GROUPS = [
  "Input & headless",
  "Model & limits",
  "Permissions",
  "Sessions",
  "Configuration & extensions",
  "Web UI",
  "General",
];

const CLI_ADVANCED_GROUPS = ["Advanced integrations", "Advanced diagnostics", "Environment"];

const CLI_EXAMPLES = [
  ["positional prompt", 'nonoclaw "summarize README.md"'],
  ["stdin + JSON", 'printf \'%s\\n\' "review this diff" | nonoclaw -p --output-format json'],
  ["plan before editing", 'nonoclaw --permission-mode plan "review the migration"'],
  ["resume a session", 'nonoclaw --resume SESSION_ID "continue the task"'],
  ["resume the latest session", 'nonoclaw --continue "keep going"'],
  ["local web UI", "nonoclaw --serve-http 127.0.0.1:8765 --model MODEL_ID"],
  ["LAN web UI", "nonoclaw --serve-http 0.0.0.0:8765 --public-url http://LAN_IP:8765"],
  [
    "explicit settings",
    'nonoclaw --settings /path/to/settings.json --model MODEL_ID "explain this project"',
  ],
] as const;

function cliReferenceGroup(item: CliReferenceItem): string {
  if (item.kind === "environment") return "Environment";
  return item.group?.trim() || "General";
}

function isAdvancedCliReference(item: CliReferenceItem): boolean {
  const group = cliReferenceGroup(item);
  return item.advanced === true || group === "Environment" || group.startsWith("Advanced");
}

function groupCliReference(
  items: CliReferenceItem[],
  preferredOrder: readonly string[],
): [string, CliReferenceItem[]][] {
  const groups = new Map<string, CliReferenceItem[]>();
  for (const item of items) {
    const group = cliReferenceGroup(item);
    const groupItems = groups.get(group) ?? [];
    groupItems.push(item);
    groups.set(group, groupItems);
  }
  const preferred = preferredOrder.filter((group) => groups.has(group));
  const remaining = [...groups.keys()]
    .filter((group) => !preferred.includes(group))
    .sort((left, right) => left.localeCompare(right));
  return [...preferred, ...remaining].map((group) => [group, groups.get(group)!]);
}

function CliReferenceRow({ item }: { item: CliReferenceItem }) {
  const metadata = [
    item.kind === "environment" ? "environment variable" : null,
    item.default_values?.length ? `default: ${item.default_values.join(", ")}` : null,
    item.possible_values?.length ? `values: ${item.possible_values.join(" | ")}` : null,
    item.repeatable ? "repeatable" : null,
    item.value_delimiter ? `delimiter: ${JSON.stringify(item.value_delimiter)}` : null,
  ].filter((value): value is string => Boolean(value));

  return (
    <div className="cli-ref__flag cli-ref__flag--rich">
      <div className="cli-ref__row">
        <span className="cli-ref__name">{item.name}</span>
        <span className="cli-ref__desc">{item.description}</span>
      </div>
      {metadata.length > 0 && (
        <div className="cli-ref__meta">
          {metadata.map((value) => (
            <span key={value} className="cli-ref__chip">{value}</span>
          ))}
        </div>
      )}
      {item.safety && <div className="cli-ref__safety"><strong>Safety:</strong> {item.safety}</div>}
    </div>
  );
}

function CliReferenceGroups({ groups }: { groups: [string, CliReferenceItem[]][] }) {
  return (
    <>
      {groups.map(([group, groupItems]) => (
        <div key={group} className="cli-ref__group">
          <div className="cli-ref__group-title">
            <span>{group}</span>
            <span className="cli-ref__group-count">{groupItems.length}</span>
          </div>
          {groupItems.map((item) => <CliReferenceRow key={item.name} item={item} />)}
        </div>
      ))}
    </>
  );
}

function CliRef({ items }: { items: CliReferenceItem[] }) {
  const primaryItems = items.filter((item) => !isAdvancedCliReference(item));
  const advancedItems = items.filter(isAdvancedCliReference);
  const primaryGroups = groupCliReference(primaryItems, CLI_PRIMARY_GROUPS);
  const advancedGroups = groupCliReference(advancedItems, CLI_ADVANCED_GROUPS);

  return (
    <div className="cli-ref">
      <div className="cli-ref__ex">
        <div className="cli-ref__ex-title">Common recipes</div>
        {CLI_EXAMPLES.map(([label, command]) => (
          <div key={label} className="cli-ref__example">
            <span className="cli-ref__example-label"># {label}</span>
            <code className="cli-ref__example-command">{command}</code>
          </div>
        ))}
      </div>
      <div className="cli-ref__constraint">
        Operating modes are mutually exclusive. <code>--public-url</code> and <code>--tunnel</code>{" "}
        require <code>--serve-http</code>; resume, continue, list, and no-session choices cannot be mixed.
      </div>
      <CliReferenceGroups groups={primaryGroups} />
      {advancedItems.length > 0 && (
        <details className="cli-ref__advanced">
          <summary>
            <span>Advanced</span>
            <span className="cli-ref__group-count">{advancedItems.length}</span>
          </summary>
          <div className="cli-ref__advanced-body">
            <CliReferenceGroups groups={advancedGroups} />
          </div>
        </details>
      )}
      {items.length === 0 && <div className="acc-empty">CLI metadata unavailable</div>}
    </div>
  );
}

function ConfigRef({ items }: { items: { name: string; description: string }[] }) {
  return (
    <>
      <div className="acc-empty" style={{ marginTop: 8 }}>settings fields</div>
      {items.map((item) => (
        <div key={item.name} className="cli-ref__flag">
          <span className="cli-ref__name">{item.name}</span>
          <span className="cli-ref__desc">{item.description}</span>
        </div>
      ))}
    </>
  );
}

// ── Project summary (reads live session/token state from the store) ──────────


function ExecutionLocation() {
  const entries = useStore((s) => s.traceEntries);
  const recent = entries.filter((entry) => entry.kind === "tool_result" && entry.details.execution_location).slice(-12).reverse();
  const counts = recent.reduce<Record<string, number>>((all, entry) => {
    const location = String(entry.details.execution_location);
    all[location] = (all[location] ?? 0) + 1;
    return all;
  }, {});
  return (
    <div className="execution-location">
      <div className="execution-location__head"><span>执行位置</span><span className="tag">最近 {recent.length} 次</span></div>
      <div className="execution-location__summary">
        {Object.entries(counts).map(([location, count]) => <span key={location}>{location.toUpperCase()} {count}</span>)}
        {recent.length === 0 && <span>等待工具执行</span>}
      </div>
      {recent.slice(0, 4).map((entry) => <div className="execution-location__row" key={entry.id}>
        <span>{String(entry.details.execution_location).toUpperCase()}</span>
        <span>{entry.summary}</span>
      </div>)}
    </div>
  );
}

function RuntimeAuthority({ info }: { info: ProjectInfo | null }) {
  const runtime = info?.runtime;
  if (!runtime) return null;
  const mode = runtime.execution_mode === "native" ? "Native VM" : runtime.execution_mode === "hybrid" ? "Hybrid VM" : runtime.execution_mode === "local" ? "宿主机" : "共享 VM";
  const vm = runtime.vm_status === "not_required" ? "无需 VM" : runtime.vm_ready ? `VM 就绪 · ${runtime.vm_backend ?? "VM"}` : `VM ${runtime.vm_status}`;
  return (
    <div className="runtime-authority" aria-label="项目运行状态">
      <div className="runtime-authority__head"><strong>项目运行状态</strong><span className={`dot ${runtime.vm_ready || runtime.vm_status === "not_required" ? "on" : runtime.vm_status === "stopped" ? "off" : "bad"}`} /></div>
      <div className="runtime-authority__grid">
        <span>执行</span><b>{mode}</b>
        <span>文件权威</span><b>{runtime.workspace_authority.toUpperCase()}</b>
        <span>Git 权威</span><b>{runtime.git_authority.toUpperCase()}</b>
        <span>工作区</span><code title={runtime.workspace_root}>{runtime.workspace_root}</code>
        <span>状态</span><b>{vm}</b>
      </div>
    </div>
  );
}

function SystemSection({ info }: { info: ProjectInfo | null }) {
  const system = info?.system;
  if (!system) return <div className="acc-empty">runtime probe has not completed</div>;
  return (
    <div>
      <div className="acc-empty">
        completed {new Date(system.completed_at_ms).toLocaleString()} · timeout {system.timeout_ms} ms · output limit {system.output_limit_bytes.toLocaleString()} bytes
      </div>
      {system.entries.map((entry) => {
        const dot = entry.status === "available" ? "on" : entry.status === "missing" ? "off" : "bad";
        return (
          <div className="insight-row" key={entry.name}>
            <div className="insight-row__top">
              <span className={`dot ${dot}`} />
              <span className="insight-row__name">{entry.name.split(".").pop()}</span>
              <span className="tag">{entry.status}</span>
            </div>
            <div className="insight-row__meta">path: {entry.path ?? "—"}</div>
            <div className="insight-row__meta">
              version: {entry.version ?? "—"}
              {entry.expected_version ? ` · expected ${entry.expected_version}` : ""}
            </div>
            <div className="insight-row__meta">source: {entry.resolution_source}</div>
            {entry.suggestion && <div className="insight-row__meta">fix: {entry.suggestion}</div>}
          </div>
        );
      })}
      <div className="insight-row">
        <div className="insight-row__top">
          <span className={`dot ${system.python_venv.status === "available" ? "on" : system.python_venv.status === "invalid" ? "bad" : "off"}`} />
          <span className="insight-row__name">Python virtual environment</span>
          <span className="tag">{system.python_venv.status}</span>
        </div>
        <div className="insight-row__meta">python: {system.python_venv.python_path ?? "—"}</div>
        <div className="insight-row__meta">required: {system.python_venv.required ? "yes" : "no"}</div>
        {system.python_venv.suggestion && <div className="insight-row__meta">fix: {system.python_venv.suggestion}</div>}
      </div>
      <div className="insight-row">
        <div className="insight-row__top">
          <span className={`dot ${system.markitdown.status === "available" ? "on" : system.markitdown.status === "invalid" ? "bad" : "off"}`} />
          <span className="insight-row__name">MarkItDown</span>
          <span className="tag">{system.markitdown.status}</span>
        </div>
        <div className="insight-row__meta">path: {system.markitdown.path ?? "—"}</div>
        {system.markitdown.version && <div className="insight-row__meta">v{system.markitdown.version}</div>}
        {system.markitdown.suggestion && <div className="insight-row__meta">fix: {system.markitdown.suggestion}</div>}
      </div>
    </div>
  );
}

function ProjectKv({ info }: { info: ProjectInfo | null }) {
  const sessionId = useStore((s) => s.sessionId);
  const inputTokens = useStore((s) => s.inputTokens + s.cacheReadTokens + s.cacheWriteTokens);
  const outputTokens = useStore((s) => s.outputTokens);
  const cwd = info?.cwd ?? "—";
  const proxy = info?.proxy;
  const route = proxy?.active
    ? (proxy.probe === "failed" ? "代理不可用" : "代理")
    : (proxy?.probe === "blocked" || (proxy?.probe === "invalid" && proxy.mode === "on") ? "已阻止" : "直连");
  const short = (p: string) => (p.length > 40 ? "…" + p.slice(-39) : p);

  return (
    <div className="kv">
      <div className="kv__row">
        <span className="kv__k">cwd</span>
        <span className="kv__v" title={cwd}>
          {short(cwd)}
        </span>
      </div>
      <div className="kv__row">
        <span className="kv__k">model</span><span className="kv__v">{info?.model ?? "—"}</span>
      </div>
      <div className="kv__row">
        <span className="kv__k">视频任务</span><span className="kv__v">{info?.video_tasks_in_flight ?? "—"}</span>
      </div>
      <div className="kv__row">
        <span className="kv__k">window</span>
        <span className="kv__v">
          {info?.context_window ? `${info.context_window.toLocaleString()} tok` : "—"}
        </span>
      </div>
      <div className="kv__row">
        <span className="kv__k">compact at</span>
        <span className="kv__v">
          {info?.runtime_budget?.auto === false ? "已关闭" : info ? info.compact_threshold.toLocaleString() + " tok" : "—"}
        </span>
      </div>
      <div className="kv__row">
        <span className="kv__k">session</span>
        <span className="kv__v">{sessionId ? sessionId.slice(0, 8) : "—"}</span>
      </div>
      <div className="kv__row">
        <span className="kv__k">tools</span>
        <span className="kv__v">{info?.tools.length ?? 0}</span>
      </div>
      <div className="kv__row">
        <span className="kv__k">mcp</span>
        <span className="kv__v">{info?.mcp_servers.length ?? 0}</span>
      </div>
      <div className="kv__row">
        <span className="kv__k">skills</span>
        <span className="kv__v">{info?.skills.length ?? 0}</span>
      </div>
      <div className="kv__row">
        <span className="kv__k">git</span>
        <span className="kv__v">
          {info?.git ? `${gitSource(info.git)} · ${gitStatus(info.git)}` : "—"}
        </span>
      </div>
      <div className="kv__row">
        <span className="kv__k">proxy</span>
        <span className="kv__v" title={proxy?.message}>
          {proxy
            ? `${proxy.mode} · ${route}${proxy.active && proxy.endpoint ? ` · ${proxy.endpoint}` : ""}`
            : "—"}
        </span>
      </div>
      {proxy?.message && (
        <div className="kv__row">
          <span className="kv__k">proxy note</span>
          <span className="kv__v" title={proxy.message}>{proxy.message}</span>
        </div>
      )}
      {(inputTokens > 0 || outputTokens > 0) && (
        <div className="kv__row">
          <span className="kv__k">tokens</span>
          <span className="kv__v">
            in {inputTokens.toLocaleString()} · out {outputTokens.toLocaleString()}
          </span>
        </div>
      )}
    </div>
  );
}

const limitNames: Record<string,string> = {
  systemPromptTokens:"系统提示",toolSchemaTokens:"工具定义",skillIndexTokens:"技能索引",
  projectRulesTokens:"项目规则",memoryTokens:"记忆总额",memoryBeadsTokens:"任务记忆",
  memoryFactsTokens:"事实记忆",memoryWikiTokens:"知识库",memoryIndexTokens:"记忆索引",
  gitTokens:"Git",singleToolResultTokens:"单次工具结果",historyTokens:"历史配置上限",attachmentTokens:"附件",
};
function BudgetDetails({info}: {info:ProjectInfo | null}) {
  const b = info?.runtime_budget;
  if (!b || !info) return <div className="acc-empty">暂无运行预算</div>;
  const rows: [string, string | number][] = [
    ["当前模型",info.model],["上下文窗口",info.context_window ?? "未声明"],["输出上限",b.output],
    ["自动压缩",b.auto ? "开启" : "关闭"],["总量预压缩 / 强制",b.prefire.toLocaleString()+" / "+info.compact_threshold.toLocaleString()],
    ["历史预压缩 / 强制",b.historyPrefire.toLocaleString()+" / "+b.history.toLocaleString()],
    ["摘要模型",b.model],["摘要输出上限",b.summaryOutput],["保留最近轮数",b.keep],
    ["微压缩 / 裁剪（超过）",b.micro+" / "+b.prune+" 字符"],["保护区 / 区外老化距离",b.recent+" / "+b.aging+" 条"],
    ["字符 / token",b.charsPerToken],["预算 / 提示",b.mode+" / "+b.profile],["技能披露",b.disclosure],
    ...Object.entries(b.limits).map(([k,v]): [string,number]=>[limitNames[k] ?? k,v]),
  ];
  return <div className="kv">
    <div className="acc-empty">预算单位为 token。{b.auto ? "总量或历史任一达到阈值即进入对应阶段。" : "自动压缩已关闭，以下为配置值。"}微压缩保护最近消息，老化距离从保护区边界计算。历史发送上限仍生效。</div>
    {rows.map(([key,value])=><div className="kv__row" key={key}><span className="kv__k">{key}</span>
      <span className="kv__v" title={String(value)}>{value.toLocaleString()}</span></div>)}
  </div>;
}
