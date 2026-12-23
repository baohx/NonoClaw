import { useEffect, useRef, useState } from "react";
import type { ClientMsg, GitResult } from "./types";
import { getBrowserAccessToken, sanitizeBrowserText } from "./security";

type Request = Extract<ClientMsg, { type: "git_action" }>;
type Check = { cwd: string; checking: boolean; error?: string; behind?: number; branch?: string; head?: string };

export function useRemoteCheck(cwd: string, ready: boolean, request: (msg: Request) => Promise<GitResult>) {
  const [check, setCheck] = useState<Check>();
  const current = useRef<Check>();
  function observe(result: GitResult, fetched = false) {
    if (result.ok && result.view && result.cwd === current.current?.cwd) {
      const { branch, head, distance } = result.view;
      setCheck(previous => previous?.error && !fetched ? previous :
        { cwd: result.cwd, checking: false, branch, head, behind: distance?.[1] });
    }
    return result;
  }
  useEffect(() => {
    current.current = undefined;
    setCheck(undefined);
    return () => { current.current = undefined; };
  }, [cwd]);
  useEffect(() => {
    if (!cwd || !ready || current.current || getBrowserAccessToken(window.location.search) ||
        !["localhost", "127.0.0.1", "[::1]"].includes(window.location.hostname)) return;
    const pending = { cwd, checking: true };
    current.current = pending;
    setCheck(pending);
    queueMicrotask(async () => {
      if (current.current !== pending) return;
      let result = await request({ type: "git_action", cwd, action: { kind: "inspect" } });
      if (current.current !== pending) return;
      const view = result.view;
      if (result.ok && view?.branch && view.head && /^(https:\/\/github\.com\/|git@github\.com:)/.test(view.remote)) {
        result = await request({ type: "git_action", cwd,
          action: { kind: "fetch", version: view.version, remote: view.remote, background: true } });
      }
      if (current.current === pending) {
        if (result.ok && result.view) observe(result, true);
        else setCheck({ cwd, checking: false, error: sanitizeBrowserText(result.message) });
      }
    });
  }, [cwd, ready, request]);
  return { remoteCheck: check?.cwd === cwd ? check : undefined, observe };
}
