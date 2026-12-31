//! Shared Ark (Doubao/Seedance) video request payload parts.
//!
//! Two sibling call sites built these parts independently and shipped the
//! same root-cause bug twice in two days (7942922: missing `role` on
//! reference/i2v image parts in the HTTP service path; 1844fef: the same
//! omission plus silent `asset://` URL drops in the agent-tool path). The
//! fix history proved a verbal "keep both in sync" convention worthless —
//! this module makes the duplicated shape physically impossible (bead
//! 3f7a52c9, option B: share the image-part constructors).
//!
//! `asset://` resolution stays at the call sites (they read files
//! differently); the resolved URL/data must flow through these constructors.

use serde_json::{json, Value};

/// Role tags Ark assigns to image parts. `reference_image` is the
/// multi-reference / i2v role; first/last frame roles cannot be mixed with
/// it in one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArkImageRole {
    ReferenceImage,
    FirstFrame,
    LastFrame,
}

impl ArkImageRole {
    fn as_str(self) -> &'static str {
        match self {
            ArkImageRole::ReferenceImage => "reference_image",
            ArkImageRole::FirstFrame => "first_frame",
            ArkImageRole::LastFrame => "last_frame",
        }
    }
}

/// One Ark `content` text part.
pub fn ark_text_part(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

/// One Ark `content` image part. Ark rejects image parts without a role
/// ("role must be specified for image contents") — the bug both sibling
/// sites shipped. Routing every image part through here makes the omission
/// unrepresentable.
pub fn ark_image_part(url: &str, role: ArkImageRole) -> Value {
    json!({
        "type": "image_url",
        "role": role.as_str(),
        "image_url": { "url": url }
    })
}

/// Build the full Seedance `content` array from a prompt and optional images.
/// - no images → text-only part
/// - exactly 2 images with first/last frame roles → first_last_frame mode
/// - otherwise → every image tagged `reference_image`
pub fn ark_content_parts(prompt: &str, images: &[String], mode: &str) -> Vec<Value> {
    let mut parts = vec![ark_text_part(prompt)];
    if mode == "first_last_frame" && images.len() >= 2 {
        parts.push(ark_image_part(&images[0], ArkImageRole::FirstFrame));
        parts.push(ark_image_part(&images[1], ArkImageRole::LastFrame));
    } else {
        for image in images {
            parts.push(ark_image_part(image, ArkImageRole::ReferenceImage));
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_only_has_no_image_parts() {
        let parts = ark_content_parts("a cat", &[], "t2v");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[0]["text"], "a cat");
    }

    #[test]
    fn reference_images_carry_role_and_url() {
        // The exact shape both sibling bugs got wrong: role present, URL
        // passed through (never dropped).
        let parts = ark_content_parts(
            "p",
            &[
                "asset://a.png".to_string(),
                "data:image/png;base64,xx".to_string(),
            ],
            "reference",
        );
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[1]["role"], "reference_image");
        assert_eq!(parts[1]["image_url"]["url"], "asset://a.png");
        assert_eq!(parts[2]["role"], "reference_image");
        assert_eq!(parts[2]["image_url"]["url"], "data:image/png;base64,xx");
    }

    #[test]
    fn first_last_frame_roles_are_distinct() {
        let parts = ark_content_parts(
            "p",
            &["first.png".to_string(), "last.png".to_string()],
            "first_last_frame",
        );
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[1]["role"], "first_frame");
        assert_eq!(parts[2]["role"], "last_frame");
    }

    #[test]
    fn every_image_part_has_a_role() {
        // Invariant across all modes: no image part may lack a role — the
        // Ark API rejects it ("role must be specified for image contents").
        for mode in ["t2v", "i2v", "reference", "first_last_frame"] {
            for n in 0..3 {
                let images: Vec<String> = (0..n).map(|i| format!("img{i}.png")).collect();
                for part in ark_content_parts("p", &images, mode) {
                    if part["type"] == "image_url" {
                        assert!(
                            part["role"].is_string() && !part["role"].as_str().unwrap().is_empty(),
                            "image part without role in mode={mode} n={n}"
                        );
                    }
                }
            }
        }
    }
}
