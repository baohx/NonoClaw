import type { SessionInfoWire } from "./types";

export function sessionLabel(session: SessionInfoWire) {
  if (session.title?.trim()) return session.title.trim();
  const summary = session.summary.trim().replace(/^<conversation_history_summary>\s*(?:<goal>)?\s*/, "");
  return summary || "新对话";
}
