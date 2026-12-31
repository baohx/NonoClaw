//! Provider-independent token-budget presets and configuration overlays.

use serde::{Deserialize, Serialize};

/// High-level payload policy. `Standard` preserves compatibility-oriented
/// defaults; `Ultra` aggressively reduces every request's real payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TokenMode {
    #[default]
    Standard,
    Ultra,
}

impl TokenMode {
    pub fn parse(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "ultra" => Self::Ultra,
            _ => Self::Standard,
        }
    }

    pub fn is_ultra(self) -> bool {
        self == Self::Ultra
    }
}

/// Partial per-partition token limits as represented in settings files.
#[derive(schemars::JsonSchema, Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextBudgetSettings {
    #[serde(rename = "systemPromptTokens", default)]
    pub system_prompt_tokens: Option<usize>,
    #[serde(rename = "toolSchemaTokens", default)]
    pub tool_schema_tokens: Option<usize>,
    #[serde(rename = "skillIndexTokens", default)]
    pub skill_index_tokens: Option<usize>,
    #[serde(rename = "projectRulesTokens", default)]
    pub project_rules_tokens: Option<usize>,
    #[serde(rename = "memoryTokens", default)]
    pub memory_tokens: Option<usize>,
    /// Beads (active tasks) budget inside the memory partition.
    #[serde(rename = "memoryBeadsTokens", default)]
    pub memory_beads_tokens: Option<usize>,
    /// Facts budget inside the memory partition.
    #[serde(rename = "memoryFactsTokens", default)]
    pub memory_facts_tokens: Option<usize>,
    /// LLM-Wiki index budget inside the memory partition.
    #[serde(rename = "memoryWikiTokens", default)]
    pub memory_wiki_tokens: Option<usize>,
    /// Legacy MEMORY.md / per-file budget inside the memory partition.
    #[serde(rename = "memoryIndexTokens", default)]
    pub memory_index_tokens: Option<usize>,
    #[serde(rename = "gitTokens", default)]
    pub git_tokens: Option<usize>,
    #[serde(rename = "singleToolResultTokens", default)]
    pub single_tool_result_tokens: Option<usize>,
    #[serde(rename = "historyTokens", default)]
    pub history_tokens: Option<usize>,
    #[serde(rename = "attachmentTokens", default)]
    pub attachment_tokens: Option<usize>,
}

impl ContextBudgetSettings {
    pub fn merge_from(&mut self, overlay: &Self) {
        macro_rules! replace_present {
            ($field:ident) => {
                if overlay.$field.is_some() {
                    self.$field = overlay.$field;
                }
            };
        }
        replace_present!(system_prompt_tokens);
        replace_present!(tool_schema_tokens);
        replace_present!(skill_index_tokens);
        replace_present!(project_rules_tokens);
        replace_present!(memory_tokens);
        replace_present!(memory_beads_tokens);
        replace_present!(memory_facts_tokens);
        replace_present!(memory_wiki_tokens);
        replace_present!(memory_index_tokens);
        replace_present!(git_tokens);
        replace_present!(single_tool_result_tokens);
        replace_present!(history_tokens);
        replace_present!(attachment_tokens);
    }

    pub fn fields(&self) -> [(&'static str, Option<usize>); 13] {
        [
            ("systemPromptTokens", self.system_prompt_tokens),
            ("toolSchemaTokens", self.tool_schema_tokens),
            ("skillIndexTokens", self.skill_index_tokens),
            ("projectRulesTokens", self.project_rules_tokens),
            ("memoryTokens", self.memory_tokens),
            ("memoryBeadsTokens", self.memory_beads_tokens),
            ("memoryFactsTokens", self.memory_facts_tokens),
            ("memoryWikiTokens", self.memory_wiki_tokens),
            ("memoryIndexTokens", self.memory_index_tokens),
            ("gitTokens", self.git_tokens),
            ("singleToolResultTokens", self.single_tool_result_tokens),
            ("historyTokens", self.history_tokens),
            ("attachmentTokens", self.attachment_tokens),
        ]
    }
}

/// Fully resolved limits used by the engine. Values are in estimated tokens;
/// conversion to character caps happens at the final payload boundary using
/// the active model's `charsPerToken` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextBudget {
    pub system_prompt_tokens: usize,
    pub tool_schema_tokens: usize,
    pub skill_index_tokens: usize,
    pub project_rules_tokens: usize,
    pub memory_tokens: usize,
    /// Memory partition: active-task beads. Sums with the other memory
    /// partitions to `memory_tokens` (the total memory cap).
    pub memory_beads_tokens: usize,
    /// Memory partition: importance-ranked facts.
    pub memory_facts_tokens: usize,
    /// Memory partition: LLM-Wiki index preview.
    pub memory_wiki_tokens: usize,
    /// Memory partition: legacy MEMORY.md + per-file entries.
    pub memory_index_tokens: usize,
    pub git_tokens: usize,
    pub single_tool_result_tokens: usize,
    pub history_tokens: usize,
    pub attachment_tokens: usize,
}

impl ContextBudget {
    pub const fn standard() -> Self {
        Self {
            system_prompt_tokens: 16_000,
            tool_schema_tokens: 24_000,
            skill_index_tokens: 2_000,
            project_rules_tokens: 16_000,
            memory_tokens: 32_000,
            memory_beads_tokens: 6_000,
            memory_facts_tokens: 10_000,
            memory_wiki_tokens: 10_000,
            memory_index_tokens: 6_000,
            git_tokens: 8_000,
            single_tool_result_tokens: 20_000,
            // Leave room for the declared model context window. The old
            // 450k cap caused 1M-context models to compact around 360k
            // history tokens even when the provider could safely accept much
            // more.
            history_tokens: 900_000,
            attachment_tokens: 150_000,
        }
    }

    pub const fn ultra() -> Self {
        Self {
            system_prompt_tokens: 4_000,
            tool_schema_tokens: 8_000,
            skill_index_tokens: 500,
            project_rules_tokens: 4_000,
            memory_tokens: 8_000,
            memory_beads_tokens: 2_000,
            memory_facts_tokens: 2_000,
            memory_wiki_tokens: 2_000,
            memory_index_tokens: 2_000,
            git_tokens: 2_000,
            single_tool_result_tokens: 5_000,
            history_tokens: 80_000,
            attachment_tokens: 20_000,
        }
    }

    pub fn resolve(
        mode: TokenMode,
        overlay: Option<&ContextBudgetSettings>,
        legacy_skill_index_tokens: Option<usize>,
    ) -> Self {
        let mut resolved = if mode.is_ultra() {
            Self::ultra()
        } else {
            Self::standard()
        };
        if let Some(value) = legacy_skill_index_tokens {
            resolved.skill_index_tokens = value;
        }
        if let Some(overlay) = overlay {
            macro_rules! apply {
                ($field:ident) => {
                    if let Some(value) = overlay.$field {
                        resolved.$field = value;
                    }
                };
            }
            apply!(system_prompt_tokens);
            apply!(tool_schema_tokens);
            apply!(skill_index_tokens);
            apply!(project_rules_tokens);
            apply!(memory_tokens);
            apply!(memory_beads_tokens);
            apply!(memory_facts_tokens);
            apply!(memory_wiki_tokens);
            apply!(memory_index_tokens);
            apply!(git_tokens);
            apply!(single_tool_result_tokens);
            apply!(history_tokens);
            apply!(attachment_tokens);
        }
        resolved
    }

    pub fn chars(tokens: usize, chars_per_token: usize) -> usize {
        tokens.saturating_mul(chars_per_token.max(1))
    }

    /// Keep the sum of all independent context partitions below the model's
    /// usable window. The old resolver capped compaction, but allowed the
    /// partition caps themselves to sum past the window. Scale all partitions
    /// proportionally so the limits remain internally consistent.
    pub fn fit_within_context_window(
        self,
        context_window: Option<usize>,
        output_tokens: u32,
    ) -> Self {
        let mut fit = self.fit_memory_partitions();
        let Some(window) = context_window else {
            return fit;
        };
        let available = window
            .saturating_sub(output_tokens as usize)
            .saturating_sub(crate::settings::COMPACT_SAFETY_MARGIN);
        let total = fit.total_tokens();
        if total <= available || total == 0 {
            return fit;
        }
        let scale = available as u128;
        let total = total as u128;
        macro_rules! scale {
            ($field:ident) => {
                fit.$field = ((fit.$field as u128 * scale) / total) as usize;
            };
        }
        scale!(system_prompt_tokens);
        scale!(tool_schema_tokens);
        scale!(skill_index_tokens);
        scale!(project_rules_tokens);
        scale!(memory_tokens);
        scale!(memory_beads_tokens);
        scale!(memory_facts_tokens);
        scale!(memory_wiki_tokens);
        scale!(memory_index_tokens);
        scale!(git_tokens);
        scale!(single_tool_result_tokens);
        scale!(history_tokens);
        scale!(attachment_tokens);
        fit
    }

    fn fit_memory_partitions(mut self) -> Self {
        let total = self
            .memory_beads_tokens
            .saturating_add(self.memory_facts_tokens)
            .saturating_add(self.memory_wiki_tokens)
            .saturating_add(self.memory_index_tokens);
        if total <= self.memory_tokens || total == 0 {
            return self;
        }
        let cap = self.memory_tokens as u128;
        let total = total as u128;
        self.memory_beads_tokens = (self.memory_beads_tokens as u128 * cap / total) as usize;
        self.memory_facts_tokens = (self.memory_facts_tokens as u128 * cap / total) as usize;
        self.memory_wiki_tokens = (self.memory_wiki_tokens as u128 * cap / total) as usize;
        self.memory_index_tokens = (self.memory_index_tokens as u128 * cap / total) as usize;
        self
    }

    pub fn total_tokens(self) -> usize {
        self.system_prompt_tokens
            .saturating_add(self.tool_schema_tokens)
            .saturating_add(self.skill_index_tokens)
            .saturating_add(self.project_rules_tokens)
            .saturating_add(self.memory_tokens)
            .saturating_add(self.git_tokens)
            .saturating_add(self.single_tool_result_tokens)
            .saturating_add(self.history_tokens)
            .saturating_add(self.attachment_tokens)
    }
}

impl Default for ContextBudget {
    fn default() -> Self {
        Self::standard()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ultra_is_strictly_smaller_in_every_partition() {
        let standard = ContextBudget::standard();
        let ultra = ContextBudget::ultra();
        assert!(ultra.system_prompt_tokens < standard.system_prompt_tokens);
        assert!(ultra.tool_schema_tokens < standard.tool_schema_tokens);
        assert!(ultra.skill_index_tokens < standard.skill_index_tokens);
        assert!(ultra.project_rules_tokens < standard.project_rules_tokens);
        assert!(ultra.memory_tokens < standard.memory_tokens);
        assert!(ultra.memory_beads_tokens < standard.memory_beads_tokens);
        assert!(ultra.memory_facts_tokens < standard.memory_facts_tokens);
        assert!(ultra.memory_wiki_tokens < standard.memory_wiki_tokens);
        assert!(ultra.memory_index_tokens < standard.memory_index_tokens);
        assert!(ultra.git_tokens < standard.git_tokens);
        assert!(ultra.single_tool_result_tokens < standard.single_tool_result_tokens);
        assert!(ultra.history_tokens < standard.history_tokens);
        assert!(ultra.attachment_tokens < standard.attachment_tokens);
    }

    #[test]
    fn explicit_overlay_wins_over_mode_and_legacy_skill_limit() {
        let overlay = ContextBudgetSettings {
            system_prompt_tokens: Some(321),
            skill_index_tokens: Some(123),
            memory_facts_tokens: Some(77),
            ..Default::default()
        };
        let resolved = ContextBudget::resolve(TokenMode::Ultra, Some(&overlay), Some(250));
        assert_eq!(resolved.system_prompt_tokens, 321);
        assert_eq!(resolved.skill_index_tokens, 123);
        assert_eq!(resolved.memory_facts_tokens, 77);
        assert_eq!(
            resolved.memory_beads_tokens,
            ContextBudget::ultra().memory_beads_tokens
        );
        assert_eq!(resolved.memory_tokens, ContextBudget::ultra().memory_tokens);
    }

    #[test]
    fn context_budget_fits_inside_model_window() {
        let fitted = ContextBudget::standard().fit_within_context_window(Some(1_000_000), 8_192);
        assert!(fitted.total_tokens() <= 1_000_000 - 8_192 - 2_048);
        assert!(fitted.history_tokens < ContextBudget::standard().history_tokens);
    }

    #[test]
    fn memory_subpartitions_never_exceed_memory_cap() {
        let overlay = ContextBudgetSettings {
            memory_tokens: Some(100),
            memory_beads_tokens: Some(100),
            memory_facts_tokens: Some(100),
            memory_wiki_tokens: Some(100),
            memory_index_tokens: Some(100),
            ..Default::default()
        };
        let fitted = ContextBudget::resolve(TokenMode::Standard, Some(&overlay), None)
            .fit_within_context_window(None, 8_192);
        assert!(
            fitted.memory_beads_tokens
                + fitted.memory_facts_tokens
                + fitted.memory_wiki_tokens
                + fitted.memory_index_tokens
                <= fitted.memory_tokens
        );
    }
}
