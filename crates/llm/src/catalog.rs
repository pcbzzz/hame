//! Known models and their limits.

use crate::types::ProviderId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: &'static str,
    pub provider: ProviderId,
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
        provider: ProviderId::Anthropic,
        display_name: "Claude Opus 5.5",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        reasoning_levels: CLAUDE_LEVELS,
        default_reasoning: "medium",
    },
    ModelInfo {
        id: "claude-sonnet-5-5",
        provider: ProviderId::Anthropic,
        display_name: "Claude Sonnet 5.5",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        reasoning_levels: CLAUDE_LEVELS,
        default_reasoning: "high",
    },
    ModelInfo {
        id: "claude-haiku-5-5",
        provider: ProviderId::Anthropic,
        display_name: "Claude Haiku 5.5",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        reasoning_levels: CLAUDE_LEVELS,
        default_reasoning: "medium",
    },
    ModelInfo {
        id: "claude-fable-5-2",
        provider: ProviderId::Anthropic,
        display_name: "Claude Fable 5.2",
        context_window: 1_000_000,
        max_output_tokens: 128_000,
        reasoning_levels: CLAUDE_LEVELS,
        // Anthropic's guidance for this model is to start at `high`.
        default_reasoning: "high",
    },
];

pub fn find(id: &str) -> Option<&'static ModelInfo> {
    MODELS.iter().find(|m| m.id == id)
}

/// The provider serving `model`: the catalog's entry, or Anthropic for a Claude model the
/// catalog doesn't know yet.
pub fn provider(model: &str) -> Option<ProviderId> {
    find(model).map(|m| m.provider).or_else(|| {
        model
            .starts_with("claude-")
            .then_some(ProviderId::Anthropic)
    })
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
