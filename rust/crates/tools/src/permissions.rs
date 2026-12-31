//! Permission engine. Mirrors the rule/mode logic in `src/utils/permissions/`
//! (`getNextPermissionMode`, the rule store, filesystem/bash classifiers).
//!
//! Phase 0 implements:
//!   * mode-based gating (`default` / `acceptEdits` / `auto` / `bypassPermissions`
//!     / `plan`),
//!   * allow/disallow tool-name patterns from the CLI,
//!   * composition with each tool's own `check_permissions`.
//!
//! The ML bash command classifier (`bashClassifier`) is **stubbed** — Bash
//! falls back to its own rule + the mode decision.

use nonoclaw_core::{PermissionDecision, PermissionMode, PermissionResult};

/// A configured permission gate for a session.
#[derive(Debug, Clone, Default)]
pub struct PermissionGate {
    pub mode: PermissionMode,
    pub allowed: Vec<String>,
    pub disallowed: Vec<String>,
}

impl PermissionGate {
    pub fn new(mode: PermissionMode, allowed: Vec<String>, disallowed: Vec<String>) -> Self {
        PermissionGate {
            mode,
            allowed,
            disallowed,
        }
    }

    /// Compose the gate's decision with a tool's `check_permissions` outcome.
    /// `is_read_only` is the tool's claim about this input.
    pub fn decide(
        &self,
        tool_name: &str,
        is_read_only: bool,
        tool_decision: &PermissionResult,
    ) -> PermissionDecision {
        self.decide_with_destructive(tool_name, is_read_only, false, tool_decision)
    }

    /// Resolve a tool request while preserving an explicit confirmation step
    /// for irreversible actions. The bypass mode remains an intentional user
    /// opt-in, while auto and sandbox modes cannot silently approve deletion,
    /// sending, or other destructive operations.
    pub fn decide_with_destructive(
        &self,
        tool_name: &str,
        is_read_only: bool,
        destructive: bool,
        tool_decision: &PermissionResult,
    ) -> PermissionDecision {
        // Sandbox modes are explicit security contracts. If the platform or
        // kernel cannot provide the requested OS sandbox, deny before bypass
        // or allow rules can turn the request into an unrestricted operation.
        if matches!(
            self.mode,
            PermissionMode::SandboxWorkspaceWrite
                | PermissionMode::SandboxReadOnly
                | PermissionMode::SandboxStrict
        ) && !sandbox_available(self.mode)
        {
            return PermissionDecision::deny("requested sandbox is unavailable");
        }

        // 1. Explicit disallow wins.
        if self
            .disallowed
            .iter()
            .any(|p| pattern_matches(p, tool_name))
        {
            return PermissionDecision::deny(format!("{tool_name} disallowed by config"));
        }

        // 2. Bypass skips everything else.
        if self.mode == PermissionMode::BypassPermissions {
            return PermissionDecision::allow();
        }

        // 4. Plan mode: reads allowed, writes denied.
        if self.mode == PermissionMode::Plan {
            return if is_read_only {
                PermissionDecision::allow()
            } else {
                PermissionDecision::deny("write blocked in plan mode")
            };
        }

        // 4b. Sandbox read-only / strict: reads allowed, writes denied. The
        //     kernel sandbox (Landlock/Seatbelt) is the real backstop; strict
        //     additionally narrows the readable set at the OS level.
        if self.mode == PermissionMode::SandboxReadOnly
            || self.mode == PermissionMode::SandboxStrict
        {
            return if is_read_only {
                PermissionDecision::allow()
            } else {
                PermissionDecision::deny("write blocked in sandbox read-only mode")
            };
        }

        // Explicit allow applies after hard safety modes have denied writes.
        if self.allowed.iter().any(|p| pattern_matches(p, tool_name)) {
            return PermissionDecision::allow();
        }

        // 4c. Sandbox workspace-write: auto-approve writes; the Linux Landlock
        //     sandbox enforces the workspace boundary at the OS level (writes
        //     outside the workspace are rejected by the kernel, not approved).
        if self.mode == PermissionMode::SandboxWorkspaceWrite {
            if destructive {
                return PermissionDecision::ask(format!(
                    "{tool_name} is destructive and needs confirmation"
                ));
            }
            return PermissionDecision::allow();
        }

        if destructive {
            return PermissionDecision::ask(format!(
                "{tool_name} is destructive and needs confirmation"
            ));
        }

        // 5. AcceptEdits auto-approves reads + file edits (Write, Edit).
        //    Other tools (Bash, Agent, WebFetch, etc.) still prompt.
        if self.mode == PermissionMode::AcceptEdits {
            let is_edit = tool_name == "Write" || tool_name == "Edit";
            return if is_read_only || is_edit {
                PermissionDecision::allow()
            } else {
                PermissionDecision::ask(format!("{tool_name} needs permission"))
            };
        }

        // 6. Auto mode: trust the user — auto-approve everything (reads,
        // writes, edits, shell commands) without prompting. Safety is still
        // enforced by the tool's own `check_permissions` which can hard-deny.
        if self.mode == PermissionMode::Auto {
            return PermissionDecision::allow();
        }

        // 7. Default: read-only auto-approved; writes/other -> tool decision
        //    (which is typically `Ask` and surfaces a prompt, or a Deny).
        if is_read_only {
            PermissionDecision::allow()
        } else {
            tool_decision.clone()
        }
    }

    /// In headless mode an unresolved `Ask` cannot be prompted and must be
    /// treated as a denial (mirrors non-interactive SDK behavior).
    pub fn headless_resolve(&self, decision: PermissionDecision) -> PermissionDecision {
        match decision {
            PermissionDecision::Ask { message } => PermissionDecision::Deny {
                reason: format!(
                    "{message} (auto-denied: no TTY to prompt in --print mode; \
                         use --dangerously-skip-permissions or --allowed-tools)"
                ),
            },
            other => other,
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn sandbox_available(mode: PermissionMode) -> bool {
    let sandbox_mode = match mode {
        PermissionMode::SandboxWorkspaceWrite => crate::sandbox::SandboxMode::WorkspaceWrite,
        PermissionMode::SandboxReadOnly => crate::sandbox::SandboxMode::ReadOnly,
        PermissionMode::SandboxStrict => crate::sandbox::SandboxMode::Strict,
        _ => return true,
    };
    crate::sandbox::probe(sandbox_mode)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn sandbox_available(_mode: PermissionMode) -> bool {
    false
}

/// Match a CLI rule pattern against a tool name. Supports exact names,
/// `Name(...)` spec form (matched on the name prefix), `*` wildcard, and
/// `Name*` prefix wildcards.
pub fn pattern_matches(pattern: &str, tool_name: &str) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() {
        return false;
    }
    // `Tool(spec)` -> match on the `Tool` part.
    let pat_tool = pat.split('(').next().unwrap_or(pat).trim();
    if pat_tool == "*" {
        return true;
    }
    if pat_tool == tool_name {
        return true;
    }
    wildcard_match(pat_tool, tool_name)
}

/// Minimal `*` wildcard matcher. `*` matches any sequence (including empty).
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (n, m) = (p.len(), t.len());

    // dp[i][j]: pattern[..i] matches text[..j]
    let mut dp = vec![vec![false; m + 1]; n + 1];
    dp[0][0] = true;
    for i in 1..=n {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=n {
        for j in 1..=m {
            if p[i - 1] == '*' {
                dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
            } else if p[i - 1] == t[j - 1] {
                dp[i][j] = dp[i - 1][j - 1];
            }
        }
    }
    dp[n][m]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard() {
        assert!(wildcard_match("Bash*", "Bash"));
        assert!(wildcard_match("Bash*", "BashTool"));
        assert!(!wildcard_match("Read", "Write"));
        assert!(wildcard_match("*", "anything"));
        assert!(wildcard_match("File*d", "FileRead"));
    }

    #[test]
    fn bypass_allows_everything() {
        let g = PermissionGate::new(PermissionMode::BypassPermissions, vec![], vec![]);
        let d = g.decide("Bash", false, &PermissionDecision::ask("x"));
        assert!(d.is_allow());
    }

    #[test]
    fn disallowed_wins_over_bypass_pattern_but_not_mode() {
        // disallow list is checked first and wins regardless of mode (except we
        // intentionally still respect bypass AFTER disallow? No: deny wins.)
        let g = PermissionGate::new(PermissionMode::Default, vec![], vec!["Bash".into()]);
        let d = g.decide("Bash", false, &PermissionDecision::allow());
        assert!(matches!(d, PermissionDecision::Deny { .. }));
    }

    #[test]
    fn default_readonly_auto_allowed() {
        let g = PermissionGate::new(PermissionMode::Default, vec![], vec![]);
        let d = g.decide("Read", true, &PermissionDecision::ask("x"));
        assert!(d.is_allow());
    }

    #[test]
    fn default_write_asks() {
        let g = PermissionGate::new(PermissionMode::Default, vec![], vec![]);
        let d = g.decide("Write", false, &PermissionDecision::ask("x"));
        assert!(matches!(d, PermissionDecision::Ask { .. }));
    }

    #[test]
    fn destructive_actions_are_not_auto_approved() {
        let g = PermissionGate::new(PermissionMode::Auto, vec![], vec![]);
        let d = g.decide_with_destructive("Vm", false, true, &PermissionDecision::allow());
        assert!(matches!(d, PermissionDecision::Ask { .. }));
    }

    #[test]
    fn read_only_sandbox_denies_destructive_actions() {
        let g = PermissionGate::new(PermissionMode::SandboxReadOnly, vec![], vec![]);
        let d = g.decide_with_destructive("VmFs", false, true, &PermissionDecision::allow());
        assert!(matches!(d, PermissionDecision::Deny { .. }));
    }

    #[test]
    fn headless_resolves_ask_to_deny() {
        let g = PermissionGate::new(PermissionMode::Default, vec![], vec![]);
        let d = g.headless_resolve(PermissionDecision::ask("need perm"));
        assert!(matches!(d, PermissionDecision::Deny { .. }));
    }

    #[test]
    fn plan_mode_denies_writes() {
        let g = PermissionGate::new(PermissionMode::Plan, vec![], vec![]);
        assert!(g
            .decide("Read", true, &PermissionDecision::ask("x"))
            .is_allow());
        assert!(matches!(
            g.decide("Write", false, &PermissionDecision::allow()),
            PermissionDecision::Deny { .. }
        ));
    }

    #[test]
    fn unavailable_sandbox_is_never_auto_allowed() {
        if sandbox_available(PermissionMode::SandboxWorkspaceWrite) {
            return;
        }
        let gate = PermissionGate::new(PermissionMode::SandboxWorkspaceWrite, vec![], vec![]);
        assert!(matches!(
            gate.decide("Bash", false, &PermissionDecision::allow()),
            PermissionDecision::Deny { .. }
        ));
    }
}
