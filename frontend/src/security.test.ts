import {
  browserHistoryRedactionEnabled,
  clearMobileAccessToken,
  getBrowserAccessToken,
  getMobileAccessToken,
  mobileAccessUrl,
  sanitizeBrowserText,
  sanitizeBrowserValue,
  sanitizeMediaAttachment,
  sanitizeProjectInfo,
  setBrowserHistoryRedaction,
  setMobileAccessToken,
} from "./security.ts";

function check(condition: boolean, message: string): void {
  if (!condition) throw new Error(`security invariant failed: ${message}`);
}

const filtered = sanitizeBrowserValue({
  apiKey: "sk-proj-browser-secret",
  nested: { authorization: "Bearer browser-secret", status: 503 },
  path: "src/main.ts",
});
const filteredText = JSON.stringify(filtered);
check(!filteredText.includes("sk-proj"), "API keys must be removed");
check(!filteredText.includes("Bearer"), "authorization values must be removed");
check(filteredText.includes("src/main.ts"), "safe technical metadata must remain");
check(sanitizeBrowserText("provider failed with Bearer token") === "[REDACTED]", "unsafe text must be redacted");

const attachment = sanitizeMediaAttachment({
  id: "upload-fixture",
  filename: "fixture.txt",
  extracted_text: "private attachment body sk-proj-attachment",
  image_count: 1,
  images: [{ media_type: "image/png", data: "private-image-data" }],
  uploading: false,
});
check(attachment.extracted_text === "", "attachment text must not enter the store");
check(attachment.images === undefined, "attachment images must not enter the store");
check(!JSON.stringify(attachment).includes("private"), "attachment content must be absent");

const tool = sanitizeBrowserValue({
  path: "src/main.ts",
  api_key: "sk-proj-tool-secret",
  headers: { authorization: "Bearer tool-secret" },
});
check(!JSON.stringify(tool).includes("sk-proj"), "tool inputs must not retain API keys");
check(!JSON.stringify(tool).includes("Bearer"), "tool inputs must not retain authorization");
check(JSON.stringify(tool).includes("src/main.ts"), "safe tool metadata must remain");

const projectInfo = sanitizeProjectInfo({
  cwd: "/fixture",
  model: "fixture",
  tools: [{ name: "Fixture", prompt_preview: "raw tool prompt sk-proj-prompt" }],
  skills: [{ name: "fixture", body: "raw skill body Bearer skill-secret" }],
  apiKey: "sk-proj-project-secret",
});
const storedProject = JSON.stringify(projectInfo);
check(!storedProject.includes("sk-proj"), "ProjectInfo must not retain API keys or prompts");
check(!storedProject.includes("Bearer"), "ProjectInfo must not retain credentials");
check(storedProject.includes("[tool prompt hidden]"), "tool metadata placeholder must remain");
check(storedProject.includes("[skill content kept server-side]"), "skill metadata placeholder must remain");

check(setMobileAccessToken("0123456789abcdef0123456789abcdef"), "valid mobile token must be available to QR components");
check(getMobileAccessToken() === "0123456789abcdef0123456789abcdef", "mobile token vault must round-trip in memory");
check(
  getBrowserAccessToken("") === "",
  "local reconnects must use the HttpOnly bootstrap ticket, not expose the QR token in URLs",
);
check(
  getBrowserAccessToken("?token=launch-token") === "launch-token",
  "an explicit launch token must take precedence over the runtime token",
);
for (const origin of ["http://127.0.0.1:8799", "http://localhost", "http://[::1]", "file:///bad", "invalid"]) {
  check(!mobileAccessUrl(origin, "session"), "unusable origins must never receive the QR token");
}
check(mobileAccessUrl("http://192.168.1.2:8123", "") ===
  "http://192.168.1.2:8123/?token=0123456789abcdef0123456789abcdef", "preserve LAN sharing");
check(mobileAccessUrl("https://hello.trycloudflare.com/?token=old", "a&b") ===
  "https://hello.trycloudflare.com/?token=0123456789abcdef0123456789abcdef&session=a%26b",
  "use one current credential and the selected session");
check(!setMobileAccessToken("Bearer unsafe token"), "unsafe mobile token format must be rejected");
check(getMobileAccessToken() === "", "rejected credentials must clear the vault");
clearMobileAccessToken();

// localHistoryRedaction=false bypasses the browser sanitizer (server already
// sent plaintext; the UI must not re-redact what the user opted to keep).
check(browserHistoryRedactionEnabled() === true, "redaction must default to enabled");
setBrowserHistoryRedaction(false);
check(
  sanitizeBrowserText("provider failed with Bearer token") === "provider failed with Bearer token",
  "opted-out text must pass through untouched",
);
check(
  JSON.stringify(sanitizeBrowserValue({ api_key: "sk-proj-plain", content: "body" }))
    .includes("sk-proj-plain"),
  "opted-out values must pass through untouched",
);
setBrowserHistoryRedaction(true);
check(
  sanitizeBrowserText("provider failed with Bearer token") === "[REDACTED]",
  "re-enabling must restore redaction",
);
check(!mobileAccessUrl("https://hello.trycloudflare.com", "abc"), "never share without a credential");
