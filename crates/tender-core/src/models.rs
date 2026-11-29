//! Hardcoded Nano Banana image-model allowlist and verified API token pricing.

use anyhow::{Result, bail};

#[derive(Debug, Clone, Copy)]
pub struct ImageModelSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub short_name: &'static str,
    /// USD per 1M input tokens (text + reference images), Standard tier.
    pub input_per_m: f64,
    /// USD per 1M non-image output + thinking tokens, Standard tier.
    pub text_thought_per_m: f64,
    /// USD per 1M image output tokens, Standard tier.
    pub image_per_m: f64,
    /// Multiplier for Batch tier (`0.5` = 50% off, `1.0` = no batch discount).
    pub batch_multiplier: f64,
    pub supported_sizes: &'static [&'static str],
    /// Conservative all-in 1K estimate used to project remaining images in UI.
    pub est_1k_std_usd: f64,
    pub est_1k_batch_usd: f64,
}

pub const ALLOWED_MODELS: &[ImageModelSpec] = &[
    ImageModelSpec {
        id: "gemini-nano-banana-2.1",
        display_name: "Nano Banana 2.1",
        short_name: "NB 2.1",
        input_per_m: 1.50,
        text_thought_per_m: 7.50,
        image_per_m: 30.00,
        batch_multiplier: 0.5,
        supported_sizes: &["1K", "2K", "4K"],
        est_1k_std_usd: 0.041,
        est_1k_batch_usd: 0.020,
    },
    ImageModelSpec {
        id: "gemini-3.1-flash-lite-image",
        display_name: "Nano Banana 2 Lite",
        short_name: "NB 2 Lite",
        input_per_m: 0.25,
        text_thought_per_m: 1.50,
        image_per_m: 30.00,
        batch_multiplier: 0.5,
        supported_sizes: &["1K"],
        est_1k_std_usd: 0.035,
        est_1k_batch_usd: 0.0175,
    },
    ImageModelSpec {
        id: "gemini-3.1-flash-image",
        display_name: "Nano Banana 2",
        short_name: "NB 2",
        input_per_m: 0.50,
        text_thought_per_m: 3.00,
        image_per_m: 60.00,
        batch_multiplier: 1.0,
        supported_sizes: &["0.5K", "1K", "2K", "4K"],
        est_1k_std_usd: 0.070,
        est_1k_batch_usd: 0.070,
    },
    ImageModelSpec {
        id: "gemini-3-pro-image",
        display_name: "Nano Banana Pro",
        short_name: "NB Pro",
        input_per_m: 2.00,
        text_thought_per_m: 12.00,
        image_per_m: 120.00,
        batch_multiplier: 1.0,
        supported_sizes: &["1K", "2K", "4K"],
        est_1k_std_usd: 0.142,
        est_1k_batch_usd: 0.142,
    },
];

/// Resolve an allowlisted Nano Banana image model. Rejects all text/reasoning models
/// so `tender` cannot spend Prepay credits on general compute.
pub fn resolve_model(raw: &str) -> Result<&'static ImageModelSpec> {
    let trimmed = raw.trim().strip_prefix("models/").unwrap_or(raw.trim());
    let canonical = match trimmed {
        "nb2.1" | "nano-banana-2.1" => "gemini-nano-banana-2.1",
        "nb2-lite" | "nano-banana-2-lite" => "gemini-3.1-flash-lite-image",
        "nb2" | "nano-banana-2" => "gemini-3.1-flash-image",
        "nb-pro" | "nano-banana-pro" => "gemini-3-pro-image",
        other => other,
    };

    ALLOWED_MODELS
        .iter()
        .find(|m| m.id == canonical)
        .ok_or_else(|| {
            let valid: Vec<&str> = ALLOWED_MODELS.iter().map(|m| m.id).collect();
            anyhow::anyhow!(
                "model `{raw}` is not in tender's image-only allowlist (allowed: {})",
                valid.join(", ")
            )
        })
}

pub fn validate_image_size(spec: &ImageModelSpec, size: &str) -> Result<()> {
    if spec.supported_sizes.contains(&size) {
        return Ok(());
    }
    bail!(
        "image size `{size}` is not supported by `{}` (supported: {})",
        spec.id,
        spec.supported_sizes.join(", ")
    )
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageBreakdown {
    pub input_tokens: u64,
    pub image_output_tokens: u64,
    pub text_thought_tokens: u64,
}

impl UsageBreakdown {
    /// Extract token counts from an Interactions API `usage` JSON object.
    pub fn from_interactions_usage(usage: &serde_json::Value) -> Self {
        let input_tokens = usage
            .get("total_input_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let total_output = usage
            .get("total_output_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let thought_tokens = usage
            .get("total_thought_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        let mut image_output_tokens = 0u64;
        if let Some(arr) = usage
            .get("output_tokens_by_modality")
            .and_then(|v| v.as_array())
        {
            for item in arr {
                if item.get("modality").and_then(|v| v.as_str()) == Some("image") {
                    image_output_tokens += item.get("tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                }
            }
        }

        let non_image_output = total_output.saturating_sub(image_output_tokens);
        Self {
            input_tokens,
            image_output_tokens,
            text_thought_tokens: non_image_output.saturating_add(thought_tokens),
        }
    }

    /// Extract token counts from a Gemini Batch / GenerateContent `usageMetadata` JSON object.
    pub fn from_generate_content_usage(usage: &serde_json::Value) -> Self {
        let input_tokens = usage
            .get("promptTokenCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let candidates_tokens = usage
            .get("candidatesTokenCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let thought_tokens = usage
            .get("thoughtsTokenCount")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);

        let details = usage
            .get("candidatesTokensDetails")
            .and_then(|v| v.as_array())
            .filter(|arr| !arr.is_empty());

        let (image_output_tokens, text_output_tokens) = if let Some(arr) = details {
            let mut img = 0u64;
            for item in arr {
                if item
                    .get("modality")
                    .and_then(|v| v.as_str())
                    .is_some_and(|m| m.eq_ignore_ascii_case("image"))
                {
                    img += item.get("tokenCount").and_then(|v| v.as_u64()).unwrap_or(0);
                }
            }
            (img, candidates_tokens.saturating_sub(img))
        } else {
            (candidates_tokens, 0)
        };

        Self {
            input_tokens,
            image_output_tokens,
            text_thought_tokens: text_output_tokens.saturating_add(thought_tokens),
        }
    }
}

pub fn compute_cost_usd(spec: &ImageModelSpec, service_tier: &str, usage: &UsageBreakdown) -> f64 {
    let mult = if service_tier.eq_ignore_ascii_case("batch") {
        spec.batch_multiplier
    } else {
        1.0
    };
    let raw = (usage.input_tokens as f64 * spec.input_per_m)
        + (usage.text_thought_tokens as f64 * spec.text_thought_per_m)
        + (usage.image_output_tokens as f64 * spec.image_per_m);
    (raw * mult) / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_validation_cost_matches_exact_rates() {
        let spec = resolve_model("gemini-nano-banana-2.1").unwrap();
        let usage = serde_json::json!({
            "total_tokens": 2094,
            "total_input_tokens": 17,
            "total_output_tokens": 1317,
            "output_tokens_by_modality": [
                { "modality": "image", "tokens": 1120 }
            ],
            "total_thought_tokens": 760
        });
        let breakdown = UsageBreakdown::from_interactions_usage(&usage);
        assert_eq!(breakdown.input_tokens, 17);
        assert_eq!(breakdown.image_output_tokens, 1120);
        assert_eq!(breakdown.text_thought_tokens, 957);

        let cost = compute_cost_usd(spec, "standard", &breakdown);
        assert!((cost - 0.040803).abs() < 1e-9, "got {cost}");

        let batch_cost = compute_cost_usd(spec, "batch", &breakdown);
        assert!((batch_cost - 0.0204015).abs() < 1e-9, "got {batch_cost}");
    }

    #[test]
    fn rejects_non_image_models() {
        assert!(resolve_model("gemini-4-neon").is_err());
        assert!(resolve_model("gemini-2.5-flash").is_err());
        assert!(resolve_model("claude-opus-5-5").is_err());
        assert!(resolve_model("models/gemini-nano-banana-2.1").is_ok());
        assert!(resolve_model("nb2.1").is_ok());
    }

    #[test]
    fn validates_supported_sizes() {
        let lite = resolve_model("gemini-3.1-flash-lite-image").unwrap();
        assert!(validate_image_size(lite, "1K").is_ok());
        assert!(validate_image_size(lite, "2K").is_err());
    }

    #[test]
    fn generate_content_usage_and_batch_discount() {
        let spec = resolve_model("gemini-nano-banana-2.1").unwrap();
        let detailed = serde_json::json!({
            "promptTokenCount": 17,
            "candidatesTokenCount": 1317,
            "thoughtsTokenCount": 760,
            "candidatesTokensDetails": [
                { "modality": "IMAGE", "tokenCount": 1120 },
                { "modality": "TEXT", "tokenCount": 197 }
            ]
        });
        let u1 = UsageBreakdown::from_generate_content_usage(&detailed);
        assert_eq!(u1.input_tokens, 17);
        assert_eq!(u1.image_output_tokens, 1120);
        assert_eq!(u1.text_thought_tokens, 957);
        let batch_cost = compute_cost_usd(spec, "batch", &u1);
        assert!((batch_cost - 0.0204015).abs() < 1e-9, "got {batch_cost}");

        let fallback = serde_json::json!({
            "promptTokenCount": 20,
            "candidatesTokenCount": 1120,
            "thoughtsTokenCount": 500
        });
        let u2 = UsageBreakdown::from_generate_content_usage(&fallback);
        assert_eq!(u2.input_tokens, 20);
        assert_eq!(u2.image_output_tokens, 1120);
        assert_eq!(u2.text_thought_tokens, 500);
    }
}
