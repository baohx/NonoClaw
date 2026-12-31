export type GitRemoteProvider = "github" | "gitlab" | "cursor" | "generic";

export interface GitRemoteInfo {
  name: string;
  url: string;
  pushUrl: string;
  provider: GitRemoteProvider | "unknown";
  valid: boolean;
}

const network = /^(?:https:\/\/([^\/@:]+)\/|ssh:\/\/git@([^\/@:]+)\/|git@([^:]+):)(.+)$/;
const segment = /^[A-Za-z0-9_.~@+-]{1,200}$/;

export function parseGitRemote(value: string): GitRemoteProvider | null {
  const url = value.trim();
  const match = network.exec(url);
  if (!match || /[\s?#]/.test(url) || /\.\./.test(match[1] ?? match[2] ?? match[3] ?? "")) return null;
  const host = (match[1] ?? match[2] ?? match[3] ?? "").toLowerCase();
  const path = match[4].replace(/\.git$/, "").replace(/^\//, "").split("/");
  if (((host.startsWith("github.com.") || host.endsWith(".github.com")) && host !== "github.com")
    || ((host.startsWith("gitlab.com.") || host.endsWith(".gitlab.com")) && host !== "gitlab.com")) return null;
  if (!/^[A-Za-z0-9](?:[A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$/.test(host)
    || path.length === 0 || path.length > 64 || path.some(part => !segment.test(part) || part === "." || part === "..")) return null;
  if (host === "github.com") return path.length >= 2 ? "github" : null;
  if (host === "gitlab.com" || host.startsWith("gitlab.")) return path.length >= 2 ? "gitlab" : null;
  if (host === "origin.cursor.com") return path.length >= 2 ? "cursor" : null;
  return "generic";
}

export function remoteProviderLabel(provider: GitRemoteProvider | "unknown") {
  return provider === "github" ? "GitHub" : provider === "gitlab" ? "GitLab" : provider === "cursor" ? "Cursor Origin" : provider === "generic" ? "其他 Git" : "无效远端";
}
