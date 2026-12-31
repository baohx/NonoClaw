//! Token estimation. The authoritative source of token counts is the
//! provider's own `input_tokens` report (see `last_input_tokens` in the engine
//! loop). This module provides the estimate used only for the first turn
//! (before any provider data is available) and for budget allocation.
//!
//! Estimates are **exact** for model families with a known BPE encoding
//! (OpenAI, DeepSeek, Qwen, Moonshot/Kimi, Zhipu/GLM, Mistral, MiniMax — see
//! [`tiktoken::encoding_for_model`]) via a bundled pure-Rust implementation of
//! the real tokenizer; no runtime downloads. Unknown models fall back to a
//! content-type-aware chars/token heuristic (ASCII prose ~4, code ~3, CJK ~1).

use nonoclaw_core::{ContentBlock, Message, MessageContent};
use tiktoken::CoreBpe;

/// Default chars-per-token for plain English prose. Code and JSON have
/// denser tokenization (~3 chars/token) due to symbols and short identifiers.
const CHARS_PER_TOKEN_PROSE: usize = 4;
/// Code, JSON, and structured content tokenize more finely.
const CHARS_PER_TOKEN_CODE: usize = 3;
/// Per-message structural overhead (role tags, separators).
const PER_MESSAGE_OVERHEAD: usize = 5;
const IMAGE_TOKENS: usize = 1200;

/// Char-denominated budget cost of one image block, shared by the attachment
/// enrichment (cli) and history limiting (engine) passes so both account for
/// images at the same fixed token estimate instead of raw base64 length.
pub const fn image_budget_chars() -> usize {
    IMAGE_TOKENS * CHARS_PER_TOKEN_PROSE
}

/// Real BPE encoding for a model family, when known.
///
/// Wraps `tiktoken::encoding_for_model` (bundled rank tables). `None` for
/// unknown models → callers fall back to the heuristic.
pub fn encoding_for_model(model: &str) -> Option<&'static CoreBpe> {
    // The bare `deepseek-flash` name (the 2026 on-sale V4.1 Flash model, per
    // docs/deepseek-intel-2026-10.md) falls into tiktoken's generic `deepseek`
    // prefix, which maps to the V3 rank table. Pin it to V4 before the
    // passthrough so token counts use the correct encoding.
    if model.eq_ignore_ascii_case("deepseek-flash") {
        return tiktoken::get_encoding("deepseek_v4");
    }
    tiktoken::encoding_for_model(model)
}

/// Exact BPE token count for `text` under the model's encoding, when known.
/// Falls back to the blended heuristic otherwise.
pub fn count_text_tokens(model: Option<&str>, text: &str) -> usize {
    if let Some(model) = model {
        if let Some(bpe) = encoding_for_model(model) {
            return bpe.encode(text).len();
        }
    }
    heuristic_text_tokens(text)
}

fn heuristic_text_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let cpt = blended_chars_per_token(text);
    // Counting four Han characters as one English token severely
    // underestimates mixed Chinese prompts when there is no tokenizer.
    let mut wide = 0usize;
    let mut other = 0usize;
    for c in text.chars() {
        match c as u32 {
            0x3000..=0x30ff
            | 0x3400..=0x9fff
            | 0xac00..=0xd7af
            | 0xf900..=0xfaff
            | 0xff00..=0xffef
            | 0x20000..=0x323af => wide += 1,
            _ => other += 1,
        }
    }
    wide + (other as f64 / cpt).ceil() as usize
}

/// Total char length of a message's content (across all blocks).
pub fn message_char_len(m: &Message) -> usize {
    match &m.content {
        MessageContent::Text(s) => s.chars().count(),
        MessageContent::Blocks(blocks) => blocks.iter().map(block_char_len).sum(),
    }
}

fn block_char_len(b: &ContentBlock) -> usize {
    match b {
        ContentBlock::Text { text, .. } => text.chars().count(),
        ContentBlock::ToolUse { name, input, .. } => {
            name.chars().count() + input.to_string().chars().count()
        }
        ContentBlock::ToolResult { content, .. } => match content {
            nonoclaw_core::ToolResultContent::Text(s) => s.chars().count(),
            nonoclaw_core::ToolResultContent::Blocks(bs) => bs.iter().map(block_char_len).sum(),
        },
        ContentBlock::Thinking { thinking, .. } => thinking.chars().count(),
        ContentBlock::Image { .. } => IMAGE_TOKENS * CHARS_PER_TOKEN_PROSE,
    }
}

/// Estimate the "code weight" of a character string: what fraction looks like
/// code/JSON (brackets, semicolons, short tokens) vs prose. Returns a blended
/// chars-per-token ratio.
fn blended_chars_per_token(s: &str) -> f64 {
    if s.is_empty() {
        return CHARS_PER_TOKEN_PROSE as f64;
    }
    let code_indicators = s
        .chars()
        .filter(|c| {
            matches!(
                c,
                '{' | '}'
                    | '['
                    | ']'
                    | '('
                    | ')'
                    | ';'
                    | '='
                    | '<'
                    | '>'
                    | '|'
                    | '&'
                    | '\\'
                    | '/'
                    | '*'
                    | '#'
                    | '$'
                    | '@'
                    | '`'
            )
        })
        .count();
    let ratio = code_indicators as f64 / s.chars().count() as f64;
    // Interpolate between prose (4) and code (3) based on symbol density.
    // Typical code has ~8-15% symbols; prose has <2%.
    let blend = (ratio / 0.10).min(1.0);
    CHARS_PER_TOKEN_PROSE as f64 - blend * (CHARS_PER_TOKEN_PROSE - CHARS_PER_TOKEN_CODE) as f64
}

/// Estimated tokens for a single message. Uses the exact BPE tokenizer when
/// the model's encoding is known; falls back to the heuristic otherwise.
pub fn estimate_message_tokens_for_model(model: Option<&str>, m: &Message) -> usize {
    fn block(model: Option<&str>, b: &ContentBlock) -> usize {
        match b {
            ContentBlock::Text { text, .. } => count_text_tokens(model, text),
            ContentBlock::Thinking { thinking, .. } => count_text_tokens(model, thinking),
            ContentBlock::ToolUse { name, input, .. } => {
                count_text_tokens(model, name) + count_text_tokens(model, &input.to_string())
            }
            ContentBlock::ToolResult { content, .. } => match content {
                nonoclaw_core::ToolResultContent::Text(s) => count_text_tokens(model, s),
                nonoclaw_core::ToolResultContent::Blocks(bs) => {
                    bs.iter().map(|inner| block(model, inner)).sum()
                }
            },
            ContentBlock::Image { .. } => IMAGE_TOKENS,
        }
    }
    let model = model.filter(|m| !m.is_empty());
    PER_MESSAGE_OVERHEAD
        + match &m.content {
            MessageContent::Text(s) => count_text_tokens(model, s),
            MessageContent::Blocks(blocks) => blocks.iter().map(|b| block(model, b)).sum::<usize>(),
        }
}

/// Estimated tokens for a single message using the heuristic (unknown model).
pub fn estimate_message_tokens(m: &Message) -> usize {
    estimate_message_tokens_for_model(None, m)
}

/// Estimated total prompt tokens: system text + tool schemas + all messages.
///
/// Text messages are counted with the exact BPE tokenizer when `model`'s
/// encoding is known. Tool schemas and the system prompt use the configured ratio. `chars_per_token` adjusts only
/// the fixed/structured portions (never text counted by BPE).
pub fn estimate_total_for_model(
    model: Option<&str>,
    messages: &[Message],
    system_chars: usize,
    tools_chars: usize,
    chars_per_token: usize,
) -> usize {
    let cpt = if chars_per_token == 0 {
        CHARS_PER_TOKEN_PROSE
    } else {
        chars_per_token
    };
    // Tool schemas and system prompt are structured content → use code ratio.
    let fixed_tokens = system_chars.saturating_add(tools_chars).div_ceil(cpt);
    let body_tokens: usize = messages
        .iter()
        .map(|m| estimate_message_tokens_for_model(model, m))
        .sum();
    fixed_tokens.saturating_add(body_tokens)
}

/// Estimated total using the heuristic only (callers without a model name).
pub fn estimate_total(
    messages: &[Message],
    system_chars: usize,
    tools_chars: usize,
    chars_per_token: usize,
) -> usize {
    estimate_total_for_model(None, messages, system_chars, tools_chars, chars_per_token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_rounds_reasonably() {
        let m = Message::user(MessageContent::from_text("Hello world"));
        // 11 chars / ~4 cpt ≈ 2 + 5 overhead = ~7
        let est = estimate_message_tokens(&m);
        assert!((5..=9).contains(&est), "got {est}");
    }

    #[test]
    fn code_content_estimates_higher_than_prose() {
        // Same length, but code has more symbols → more tokens.
        let prose = Message::user(MessageContent::from_text(
            "This is a sentence with words and more words here.",
        ));
        let code = Message::user(MessageContent::from_text(
            "{(\"key\": value); [arr] = func(a, b, c); return x;}",
        ));
        let prose_tokens = estimate_message_tokens(&prose);
        let code_tokens = estimate_message_tokens(&code);
        assert!(
            code_tokens >= prose_tokens,
            "code ({code_tokens}) should estimate >= prose ({prose_tokens}) for same-length text"
        );
    }

    #[test]
    fn tool_use_counts_input_json() {
        let m = Message::assistant(MessageContent::from_blocks(vec![ContentBlock::ToolUse {
            id: "tu_1".into(),
            name: "Read".into(),
            cache_control: None,
            input: serde_json::json!({"file_path": "/a/very/long/path/to/some/file.rs"}),
        }]));
        assert!(estimate_message_tokens(&m) > 0);
    }

    #[test]
    fn image_is_a_fixed_cost() {
        let m = Message::user(MessageContent::from_blocks(vec![ContentBlock::Image {
            source: nonoclaw_core::ImageSource {
                kind: "base64".into(),
                media_type: "image/png".into(),
                data: String::new(),
            },
        }]));
        assert_eq!(
            estimate_message_tokens(&m),
            IMAGE_TOKENS + PER_MESSAGE_OVERHEAD
        );
        let MessageContent::Blocks(blocks) = m.content else {
            unreachable!()
        };
        let nested = Message::user(MessageContent::from_blocks(vec![
            ContentBlock::ToolResult {
                tool_use_id: "t".into(),
                content: nonoclaw_core::ToolResultContent::Blocks(blocks),
                is_error: Some(false),
                cache_control: None,
            },
        ]));
        assert_eq!(
            estimate_message_tokens(&nested),
            IMAGE_TOKENS + PER_MESSAGE_OVERHEAD
        );
    }

    #[test]
    fn fallback_counts_cjk_and_rounds_fixed_cost_once() {
        assert_eq!(count_text_tokens(None, "中文测试abcd"), 5);
        assert_eq!(estimate_total_for_model(None, &[], 1, 3, 4), 1);
        assert_eq!(estimate_total_for_model(None, &[], 1, 4, 4), 2);
    }

    #[test]
    fn total_scales_with_messages() {
        let one = Message::user(MessageContent::from_text("x".repeat(4000)));
        let many = vec![one.clone(); 10];
        let t1 = estimate_total(&[one], 1000, 500, 4);
        let t2 = estimate_total(&many, 1000, 500, 4);
        assert!(t2 > t1 * 6); // ~10x body minus fixed overhead → well above 6x
    }

    #[test]
    fn known_model_uses_real_bpe() {
        // "Hello world" tokenizes to 2 tokens under cl100k_base/o200k_base.
        let tokens = count_text_tokens(Some("gpt-4o"), "Hello world");
        assert_eq!(tokens, 2, "exact BPE count for gpt-4o");
    }

    #[test]
    fn deepseek_alias_resolves_to_bundled_encoding() {
        // deepseek-chat maps to the bundled deepseek_v4 encoding in tiktoken.
        assert!(encoding_for_model("deepseek-chat").is_some());
        let tokens = count_text_tokens(Some("deepseek-chat"), "Hello world");
        assert!(tokens > 0);
    }

    #[test]
    fn deepseek_flash_bare_name_uses_v4_encoding() {
        // docs/deepseek-intel-2026-10.md L149: the 2026 on-sale API model name
        // is the bare `deepseek-flash` (V4.1 Flash). tiktoken's prefix table
        // maps `deepseek-v4-flash` → deepseek_v4 but the bare `deepseek-flash`
        // falls into the generic `deepseek` prefix → deepseek_v3, which is the
        // wrong rank table for a V4 model.
        //
        // Discriminator: v4's added-token table has 1,283 entries vs v3's 818
        // (encoding.rs deepseek_v4 doc comment) — `num_special_tokens()` is a
        // direct structural probe, no text-encoding assumptions needed.
        let v4 = tiktoken::get_encoding("deepseek_v4").unwrap();
        let v3 = tiktoken::get_encoding("deepseek_v3").unwrap();
        assert_ne!(
            v4.num_special_tokens(),
            v3.num_special_tokens(),
            "v4 and v3 must differ in special-token table size"
        );
        let flash = encoding_for_model("deepseek-flash").expect("bare name must resolve");
        assert_eq!(
            flash.num_special_tokens(),
            v4.num_special_tokens(),
            "deepseek-flash must use the V4 table, not V3"
        );
        // Behavior check: `<think>` is a V4-only special token (id 128821).
        assert!(flash
            .encode_with_special_tokens("<think>")
            .contains(&128821));
    }

    #[test]
    fn unknown_model_falls_back_to_heuristic() {
        // Unknown model name → no encoding → heuristic path still works.
        assert!(encoding_for_model("claude-opus-4-9999").is_none());
        let tokens = count_text_tokens(Some("claude-opus-4-9999"), "Hello world");
        assert!((2..=8).contains(&tokens));
    }

    #[test]
    fn bpe_vs_heuristic_agree_on_repeated_ascii() {
        // BPE on ASCII runs yields ~1 token/word; heuristic should be close.
        let text = "the quick brown fox jumps over the lazy dog ".repeat(10);
        let bpe = count_text_tokens(Some("gpt-4o"), &text);
        let heuristic = heuristic_text_tokens(&text);
        let diff = (bpe as i64 - heuristic as i64).unsigned_abs();
        let bound = (heuristic / 2 + 10) as u64;
        assert!(
            diff <= bound,
            "bpe={bpe} heuristic={heuristic} diff too large"
        );
    }

    #[test]
    fn estimate_total_for_model_counts_text_exactly() {
        let m = Message::user(MessageContent::from_text("Hello world"));
        let total = estimate_total_for_model(Some("gpt-4o"), &[m], 0, 0, 4);
        // 2 BPE tokens for text + 5 overhead = 7; fixed = 0.
        assert_eq!(total, 7, "got {total}");
    }
}
