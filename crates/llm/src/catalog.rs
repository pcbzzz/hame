//! Known models and their limits.

use hame_proto::control::provider::ProviderType;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: &'static str,
    /// The provider type serving it; `id` is that provider's own model id.
    pub provider_type: ProviderType,
    pub display_name: &'static str,
    pub context_window: u32,
    pub max_output_tokens: u32,
    /// The model's own reasoning levels, lowest first (D22).
    pub reasoning_levels: &'static [&'static str],
    /// The level used when a session hasn't chosen one.
    pub default_reasoning: &'static str,
}

const CLAUDE_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

pub const MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "claude-opus-5-5",
        provider_type: ProviderType::Anthropic,
        display_name: "Claude Opus 5.5",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        reasoning_levels: CLAUDE_LEVELS,
        default_reasoning: "medium",
    },
    ModelInfo {
        id: "claude-sonnet-5-5",
        provider_type: ProviderType::Anthropic,
        display_name: "Claude Sonnet 5.5",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        reasoning_levels: CLAUDE_LEVELS,
        default_reasoning: "high",
    },
    ModelInfo {
        id: "claude-haiku-5-5",
        provider_type: ProviderType::Anthropic,
        display_name: "Claude Haiku 5.5",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        reasoning_levels: CLAUDE_LEVELS,
        default_reasoning: "medium",
    },
    ModelInfo {
        id: "claude-fable-5-2",
        provider_type: ProviderType::Anthropic,
        display_name: "Claude Fable 5.2",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        reasoning_levels: CLAUDE_LEVELS,
        // Anthropic's guidance for this model is to start at `high`.
        default_reasoning: "high",
    },
];

/// A model by its provider type and that provider's own model id.
pub fn find(provider_type: ProviderType, id: &str) -> Option<&'static ModelInfo> {
    MODELS
        .iter()
        .find(|m| m.provider_type == provider_type && m.id == id)
}

/// The model a provider of this type uses when nothing chooses one.
pub fn default_model(provider_type: ProviderType) -> &'static str {
    match provider_type {
        ProviderType::Anthropic => "claude-opus-5-5",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A default level the model doesn't offer is rejected by the API on every request
    /// that doesn't choose one; a duplicate id shadows the later entry.
    #[test]
    fn every_default_level_is_one_its_model_offers_and_ids_are_unique() {
        for model in MODELS {
            assert!(
                model.reasoning_levels.contains(&model.default_reasoning),
                "{}",
                model.id
            );
            assert_eq!(MODELS.iter().filter(|m| m.id == model.id).count(), 1);
        }
    }
}
