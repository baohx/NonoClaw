import { Icon } from "./Icon";
import { useRef, useCallback, useEffect, useState } from "react";
import { useStore } from "../store";
import { getBrowserAccessToken, sanitizeBrowserText } from "../security";
import type { MediaAttachment } from "../store/slices";
import type { AttachmentRef, HarnessMode, PermissionMode, UploadResponse } from "../types";

interface Props {
  onSubmit: (text: string, attachments: AttachmentRef[], previewUrls?: Record<string, string>) => void;
  onCancel: () => void;
  onSetPermissionMode: (mode: PermissionMode) => void;
  onSetModel: (name: string) => void;
  onSetReasoningEffort: (effort: string | undefined) => void;
  disabled?: boolean;
  cancelling?: boolean;
  /** The server queue accepts submissions while a run is active: the
   * composer stays usable (submissions park as queued runs) even though the
   * run-setting selectors remain locked by `disabled`. */
  acceptsQueued?: boolean;
}

const ALLOWED_EXT = ".pdf,.docx,.doc,.txt,.md,.markdown,.png,.jpg,.jpeg";
type SlashCommand = { name: string; description: string; skill?: boolean };
const BUILTIN_SLASH_COMMANDS: SlashCommand[] = [
  { name: "clear", description: "清空当前对话" },
  { name: "compact", description: "压缩上下文并保留当前任务" },
  { name: "multi", description: "用多个模型依次比较同一个任务" },
  { name: "sdd", description: "进入需求驱动开发流程" },
];

function authenticatedApiUrl(path: string): string {
  const token = getBrowserAccessToken(window.location.search);
  return token ? `${path}?token=${encodeURIComponent(token)}` : path;
}

export default function InputBox({ onSubmit, onCancel, onSetPermissionMode, onSetModel, onSetReasoningEffort, disabled, cancelling, acceptsQueued }: Props) {
  // Text entry and attachment stay live when submissions can park in the
  // server queue; everything run-scoped (settings, stop) keys off `disabled`.
  const inputLocked = disabled && !acceptsQueued;
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const historyRef = useRef<string[]>([]);
  const historyIdx = useRef(-1);
  const draftRef = useRef("");
  const draft = useStore((state) => state.draft);
  const setDraft = useStore((state) => state.setDraft);
  const attachments = useStore((state) => state.attachments);
  const addAttachment = useStore((state) => state.addAttachment);
  const updateAttachment = useStore((state) => state.updateAttachment);
  const removeMediaAttachment = useStore((state) => state.removeAttachment);
  const clearAttachments = useStore((state) => state.clearAttachments);
  const sessionId = useStore((state) => state.sessionId);
  const harnessMode = useStore((state) => state.harnessMode);
  const harnessDefault = useStore((state) => state.harnessDefault);
  const setHarnessMode = useStore((state) => state.setHarnessMode);
  const model = useStore((state) => state.model);
  const availableModels = useStore((state) => state.availableModels);
  const projectInfo = useStore((state) => state.projectInfo);
  const reasoningEffort = useStore((state) => state.reasoningEffort);
  const permissionMode = useStore((state) => state.permissionMode);
  const [dragOver, setDragOver] = useState(false);
  const [slashSelection, setSlashSelection] = useState(0);
  const dragCounter = useRef(0);
  // Effort dial for the *current* model only. A stored effort that the newly
  // selected model does not declare is treated as unset so we never send an
  // undeclared level (the server would drop it anyway).
  const effortOptions = availableModels.find((item) => item.name === model)?.reasoning_efforts ?? [];
  const effectiveEffort = effortOptions.includes(reasoningEffort ?? "") ? reasoningEffort : undefined;
  const slashQuery = draft.match(/^\/([^\s/]*)$/)?.[1];
  const slashCommands: SlashCommand[] = slashQuery === undefined ? [] : [
    ...BUILTIN_SLASH_COMMANDS,
    ...(projectInfo?.skills ?? []).map((skill) => ({ name: skill.name, description: skill.description || "项目技能", skill: true })),
  ].filter((command, index, all) =>
    all.findIndex((item) => item.name === command.name) === index &&
    (!slashQuery || command.name.toLowerCase().includes(slashQuery.toLowerCase()))
  );

  useEffect(() => {
    setSlashSelection((current) => Math.min(current, Math.max(0, slashCommands.length - 1)));
  }, [slashCommands.length, slashQuery]);

  const chooseSlashCommand = useCallback((command: SlashCommand) => {
    setDraft(`/${command.name}${command.skill || command.name === "sdd" || command.name === "multi" ? " " : ""}`);
    requestAnimationFrame(() => textareaRef.current?.focus());
  }, [setDraft]);

  useEffect(() => {
    textareaRef.current?.focus();
  }, [sessionId]);

  useEffect(() => {
    return () => {
      const state = useStore.getState();
      state.attachments.forEach((a) => { if (a.previewUrl) URL.revokeObjectURL(a.previewUrl); });
      state.clearAttachments();
    };
  }, [sessionId]);

  // ── File upload ─────────────────────────────────────────────────────────

  const uploadFile = useCallback(async (file: File) => {
    const id = crypto.randomUUID();
    const isImage = /\.(png|jpe?g)$/i.test(file.name);
    const previewUrl = isImage ? URL.createObjectURL(file) : undefined;
    const chip: MediaAttachment = {
      id,
      filename: file.name,
      extracted_text: "",
      image_count: 0,
      uploading: true,
      previewUrl,
    };
    addAttachment(chip);

    try {
      const form = new FormData();
      form.append("file", file);
      const resp = await fetch(authenticatedApiUrl("/api/upload"), { method: "POST", body: form });
      if (!resp.ok) {
        const err = await resp.json().catch(() => ({ error: `HTTP ${resp.status}` }));
        throw new Error(err.error || `HTTP ${resp.status}`);
      }
      const data: UploadResponse = await resp.json();
      const errMsg = data.error || null;
      if (errMsg) throw new Error(errMsg);
      updateAttachment(id, {
        id: data.id,
        filename: data.filename,
        uploading: false,
        extracted_text: "",
        image_count: data.image_count,
        images: undefined,
      });
    } catch (e: unknown) {
      const msg = e instanceof Error ? sanitizeBrowserText(e.message) : "upload failed";
      updateAttachment(id, { uploading: false, error: msg });
    }
  }, [addAttachment, updateAttachment]);

  const removeAttachment = useCallback((id: string) => {
    const att = useStore.getState().attachments.find((a) => a.id === id);
    if (att?.previewUrl) URL.revokeObjectURL(att.previewUrl);
    removeMediaAttachment(id);
  }, [removeMediaAttachment]);

  const handleFiles = useCallback(
    (files: FileList | File[]) => {
      for (const f of files) {
        const ext = "." + (f.name.split(".").pop() || "").toLowerCase();
        const allowed = ALLOWED_EXT.split(",").map((s) => s.trim());
        if (!allowed.includes(ext)) continue;
        uploadFile(f);
      }
    },
    [uploadFile]
  );

  // ── Drag & drop ─────────────────────────────────────────────────────────

  const handleDragEnter = useCallback((e: React.DragEvent) => {
    e.preventDefault();
    dragCounter.current++;
    setDragOver(true);
  }, []);

  const handleDragLeave = useCallback((e: React.DragEvent) => {
    e.preventDefault();
    dragCounter.current--;
    if (dragCounter.current <= 0) {
      dragCounter.current = 0;
      setDragOver(false);
    }
  }, []);

  const handleDragOver = useCallback((e: React.DragEvent) => {
    e.preventDefault();
  }, []);

  const handleDrop = useCallback(
    (e: React.DragEvent) => {
      e.preventDefault();
      dragCounter.current = 0;
      setDragOver(false);
      if (e.dataTransfer.files.length) handleFiles(e.dataTransfer.files);
    },
    [handleFiles]
  );

  // ── Paste handler ───────────────────────────────────────────────────────

  const handlePaste = useCallback(
    (e: React.ClipboardEvent) => {
      if (e.clipboardData.files.length) {
        e.preventDefault();
        handleFiles(e.clipboardData.files);
      }
    },
    [handleFiles]
  );

  // ── Submit ──────────────────────────────────────────────────────────────

  const submit = useCallback(() => {
    const text = draft.trim();
    if (!text || inputLocked || attachments.some((attachment) => attachment.uploading)) return;
    historyRef.current.push(text);
    historyIdx.current = historyRef.current.length;
    draftRef.current = "";
    const ready: AttachmentRef[] = attachments
      .filter((attachment) => !attachment.error && !attachment.uploading)
      .map((attachment) => ({
        id: attachment.id,
        filename: attachment.filename,
        extracted_text: "",
      }));
    // Pass image preview URLs to the chat message before clearing.
    const previewUrls = attachments
      .filter((a) => !a.error && !a.uploading && a.previewUrl)
      .reduce<Record<string, string>>((map, a) => {
        map[a.id] = a.previewUrl!;
        return map;
      }, {});
    setDraft("");
    clearAttachments();
    // Revoke URLs only for attachments that won't be shown in chat
    // (errored or duplicate). Chat-shown URLs are kept for the message lifetime.
    onSubmit(text, ready, previewUrls);
  }, [attachments, clearAttachments, inputLocked, draft, onSubmit, setDraft]);

  const handleKeyDown = useCallback(
    (event: React.KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
        event.preventDefault();
        submit();
        return;
      }
      if (event.key === "ArrowUp" && !draft) {
        event.preventDefault();
        if (historyIdx.current === historyRef.current.length) draftRef.current = draft;
        if (historyIdx.current > 0) {
          historyIdx.current -= 1;
          setDraft(historyRef.current[historyIdx.current] || "");
        }
        return;
      }
      if (event.key === "ArrowDown" && !draft) {
        event.preventDefault();
        if (historyIdx.current < historyRef.current.length - 1) {
          historyIdx.current += 1;
          setDraft(historyRef.current[historyIdx.current] || "");
        } else {
          historyIdx.current = historyRef.current.length;
          setDraft(draftRef.current);
        }
        return;
      }
      if (slashCommands.length > 0 && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
        event.preventDefault();
        setSlashSelection((current) => event.key === "ArrowDown"
          ? (current + 1) % slashCommands.length
          : (current - 1 + slashCommands.length) % slashCommands.length);
        return;
      }
      if (slashCommands.length > 0 && (event.key === "Enter" || event.key === "Tab")) {
        event.preventDefault();
        chooseSlashCommand(slashCommands[slashSelection]);
        return;
      }
      if (event.key === "Escape" && slashCommands.length > 0) {
        event.preventDefault();
        setDraft("");
      }
    },
    [chooseSlashCommand, draft, setDraft, slashCommands, slashSelection, submit]
  );

  const canSend = draft.trim().length > 0 && !inputLocked && !attachments.some((attachment) => attachment.uploading);

  return (
    <div className="composer">
      {/* Hidden file input */}
      <input
        ref={fileInputRef}
        type="file"
        multiple
        accept={ALLOWED_EXT}
        style={{ display: "none" }}
        onChange={(e) => {
          if (e.target.files?.length) handleFiles(e.target.files);
          e.target.value = "";
        }}
      />

      {/* Attachment chips */}
      {attachments.length > 0 && (
        <div className="composer__attachments">
          {attachments.map((a) => (
            a.previewUrl && !a.error ? (
              <span
                key={a.id}
                className={`composer__preview-chip${a.uploading ? " composer__chip--uploading" : ""}`}
                title={a.uploading ? "uploading…" : a.filename}
              >
                <img src={a.previewUrl} alt={a.filename} className="composer__preview-img" />
                {!a.uploading && (
                  <button
                    className="composer__preview-remove"
                    onClick={() => removeAttachment(a.id)}
                    aria-label={`Remove ${a.filename}`}
                  >
                    ×
                  </button>
                )}
                {a.uploading && <span className="composer__preview-loading" />}
              </span>
            ) : (
              <span
                key={a.id}
                className={`composer__chip${a.uploading ? " composer__chip--uploading" : ""}${a.error ? " composer__chip--error" : ""}`}
                title={a.error || (a.uploading ? "uploading…" : `${a.image_count} image(s) extracted`) }
              >
                <span className="composer__chip__icon">
                  {a.uploading ? "◌" : a.error ? "✕" : "✓"}
                </span>
                <span className="composer__chip__name">{a.filename}</span>
                {!a.uploading && (
                  <button
                    className="composer__chip__remove"
                    onClick={() => removeAttachment(a.id)}
                    aria-label={`Remove ${a.filename}`}
                  >
                    ×
                  </button>
                )}
              </span>
            )
          ))}
        </div>
      )}

      <div
        className={`composer__shell${dragOver ? " composer__shell--dragover" : ""}`}
        onDragEnter={handleDragEnter}
        onDragLeave={handleDragLeave}
        onDragOver={handleDragOver}
        onDrop={handleDrop}
        onPaste={handlePaste}
      >
        {slashCommands.length > 0 && (
          <div className="composer__slash-menu" role="listbox" aria-label="斜杠命令">
            <div className="composer__slash-title">命令和技能</div>
            {slashCommands.map((command, index) => (
              <button
                key={command.name}
                type="button"
                role="option"
                aria-selected={index === slashSelection}
                className={index === slashSelection ? "is-selected" : ""}
                onMouseDown={(event) => event.preventDefault()}
                onClick={() => chooseSlashCommand(command)}
              >
                <code>/{command.name}</code>
                <span>{command.description}</span>
                {command.skill && <small>技能</small>}
              </button>
            ))}
            <div className="composer__slash-help">↑↓ 选择 · Enter 或 Tab 插入 · Esc 关闭</div>
          </div>
        )}
        <textarea
          ref={textareaRef}
          className="composer__textarea"
          value={draft}
          onKeyDown={handleKeyDown}
          onChange={(event) => setDraft(event.target.value)}
          disabled={inputLocked}
          placeholder={inputLocked ? "正在连接…" : "描述任务，或输入 / 选择技能"}
          rows={1}
        />
        <div className="composer__hint">
          <div className="composer__hint-main">
            <button
              className="composer__attach"
              onClick={() => fileInputRef.current?.click()}
              disabled={inputLocked}
              aria-label="Attach files"
              title="Attach files (PDF, DOCX, TXT, MD, images)"
            >
              <Icon name="plus" size={20}/>
            </button>
            <div className="composer__run-options" aria-label="Next run settings">
              <label>
                <select
                  aria-label="Model for next run"
                  value={model}
                  disabled={disabled}
                  onChange={(event) => onSetModel(event.target.value)}
                  title={disabled ? "Model can be changed after this run finishes" : "Model for the next run"}
                >
                  {!availableModels.length && <option value={model}>{model || "加载模型…"}</option>}
                  {availableModels.map((item) => <option key={item.name} value={item.name}>{item.label || item.name}{item.default ? " · 默认" : ""}</option>)}
                </select>
              </label>
              {harnessDefault && (
                <label className="composer__harness">
                  <select
                    aria-label="下一条消息的模式"
                    title={`当前项目 · ${harnessMode ? "手动选择" : "跟随设置"} · 下一条消息生效`}
                    value={harnessMode ?? ""}
                    disabled={inputLocked}
                    onChange={(event) => setHarnessMode(event.target.value as HarnessMode || undefined)}
                  >
                    <option value="" hidden={!harnessMode}>{
                      harnessMode ? `跟随设置（${harnessDefault}）` : harnessDefault[0].toUpperCase() + harnessDefault.slice(1)
                    }</option>
                    <option value="lean">Lean</option>
                    <option value="ultra">Ultra</option>
                    <option value="full">Full</option>
                  </select>
                </label>
              )}
              {effortOptions.length > 0 && (
                <label>
                  <select
                    aria-label="Reasoning effort for next run"
                    value={effectiveEffort ?? ""}
                    disabled={disabled}
                    onChange={(event) => onSetReasoningEffort(event.target.value || undefined)}
                    title={disabled ? "Effort can be changed after this run finishes" : "Reasoning effort for the next run"}
                  >
                    <option value="">默认推理</option>
                    {effortOptions.map((level) => <option key={level} value={level}>{level}</option>)}
                  </select>
                </label>
              )}
              <label>
                <Icon name="tool" size={14}/>
                <select
                  aria-label="Execution mode for next run"
                  value={permissionMode}
                  disabled={disabled}
                  onChange={(event) => onSetPermissionMode(event.target.value as PermissionMode)}
                  title={disabled ? "Execution mode can be changed after this run finishes" : "Permission policy for the next run"}
                >
                  <option value="default">默认权限</option>
                  <option value="acceptEdits">接受编辑</option>
                  <option value="auto">自动权限</option>
                  <option value="bypassPermissions">跳过权限检查</option>
                  <option value="plan">计划</option>
                  <option value="sandboxWorkspaceWrite">沙箱写入</option>
                  <option value="sandboxReadOnly">沙箱只读</option>
                </select>
              </label>
            </div>
          </div>
          {disabled ? (
            <button
              className="composer__stop"
              onClick={onCancel}
              disabled={cancelling}
              aria-label={cancelling ? "Stopping…" : "Stop run (Esc)"}
              title="Esc"
            >
              {cancelling ? "停止中" : "停止"}
            </button>
          ) : (
            <button
              className="composer__send"
              onClick={submit}
              disabled={!canSend}
              aria-label="发送" title="发送 (Ctrl / ⌘ + Enter)"
            >
              <Icon name="up" size={19}/>
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
