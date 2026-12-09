//! Providers as clients see them: one account each (docs/architecture/providers.md).
//! Secrets only ever travel from a local client to the daemon; nothing sends them back.

use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::control::Control;
use crate::conversation::ApiFormat;
use crate::rpc::Method;

/// A secret value: its memory is wiped when it's dropped, and its `Debug` output never shows
/// it. Copies made outside it (a frame's bytes, an HTTP library's header) aren't wiped.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The last four characters, for telling keys apart in lists.
    pub fn hint(&self) -> String {
        let start = self.0.char_indices().rev().nth(3).map_or(0, |(at, _)| at);

        self.0[start..].to_string()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// The kinds of provider hame can connect to, named as opencode, pi and models.dev name them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderType {
    Anthropic,
    #[serde(rename = "openai")]
    OpenAi,
}

impl ProviderType {
    pub const ALL: &[ProviderType] = &[ProviderType::Anthropic, ProviderType::OpenAi];

    /// The type as written in commands and shown in lists (`anthropic`).
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderType::Anthropic => "anthropic",
            ProviderType::OpenAi => "openai",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|t| t.as_str() == name)
    }

    /// The name shown to people (`Anthropic`).
    pub fn display_name(self) -> &'static str {
        match self {
            ProviderType::Anthropic => "Anthropic",
            ProviderType::OpenAi => "OpenAI",
        }
    }

    /// The model a provider of this type uses when config chooses none. A product choice no
    /// API reports, so it's the one model id hame keeps itself.
    pub fn default_model(self) -> &'static str {
        match self {
            ProviderType::Anthropic => "claude-opus-5-5",
            // OpenAI's reasoning guide recommends starting with it.
            ProviderType::OpenAi => "gpt-6.2-astra",
        }
    }

    /// Auto mode's reviewer, as each vendor's own uses: Claude Code's runs on Sonnet 5,
    /// Codex's on `gpt-5.6-luna` when signed in with an API key.
    pub fn reviewer_model(self) -> &'static str {
        match self {
            ProviderType::Anthropic => "claude-sonnet-5",
            ProviderType::OpenAi => "gpt-5.6-luna",
        }
    }

    /// The reviewer's reasoning level: Codex reviews at low effort.
    pub fn reviewer_reasoning(self) -> Option<&'static str> {
        match self {
            ProviderType::Anthropic => None,
            ProviderType::OpenAi => Some("low"),
        }
    }

    /// The API format its endpoint speaks.
    pub fn api(self) -> ApiFormat {
        match self {
            ProviderType::Anthropic => ApiFormat::AnthropicMessages,
            ProviderType::OpenAi => ApiFormat::OpenAiResponses,
        }
    }
}

/// A model as its provider's API reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// The provider's own model id.
    pub id: String,
    pub display_name: String,
    /// Tokens of input it accepts, if the provider says.
    pub context_window: Option<u32>,
    /// Tokens it can write in one response, if the provider says.
    pub max_output_tokens: Option<u32>,
    /// Its reasoning levels, lowest first; empty if it has none or the provider doesn't say.
    pub reasoning_levels: Vec<String>,
}

/// What the daemon knows about a provider, without its secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    /// Unique; the part before the `/` in a model name.
    pub name: String,
    #[serde(rename = "type")]
    pub provider_type: ProviderType,
    /// An endpoint in place of the type's own.
    pub url: Option<String>,
    /// The key's last four characters, for providers with a key.
    pub hint: Option<String>,
    /// Milliseconds since the Unix epoch.
    pub added_at: i64,
}

/// Adds a provider. Local clients only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderAdd {
    #[serde(rename = "type")]
    pub provider_type: ProviderType,
    /// Defaults to the type's name.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub secret: Option<Secret>,
    /// Check the provider accepts the secret before storing it.
    #[serde(default = "ProviderAdd::verify_by_default")]
    pub verify: bool,
}

impl Method for ProviderAdd {
    type Service = Control;
    const NAME: &'static str = "provider.add";
    type Output = ProviderInfo;
}

impl ProviderAdd {
    fn verify_by_default() -> bool {
        true
    }

    /// The name it's added under: the one given, or the type's.
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or(self.provider_type.as_str())
    }
}

/// Every model of the providers added, as their APIs report them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProviderModels {}

impl Method for ProviderModels {
    type Service = Control;
    const NAME: &'static str = "provider.models";
    type Output = Models;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Models {
    pub providers: Vec<ProviderModelList>,
}

/// One provider's models, or why they couldn't be listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModelList {
    pub provider: String,
    /// The model used when none is chosen.
    pub default_model: String,
    pub models: Vec<ModelInfo>,
    pub error: Option<String>,
}

/// The providers added, without their secrets, oldest first.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProviderList {}

impl Method for ProviderList {
    type Service = Control;
    const NAME: &'static str = "provider.list";
    type Output = Providers;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Providers {
    pub providers: Vec<ProviderInfo>,
}

/// Removes a provider and its secret. Local clients only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRemove {
    pub name: String,
}

impl Method for ProviderRemove {
    type Service = Control;
    const NAME: &'static str = "provider.remove";
    type Output = ProviderInfo;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_never_shows_in_debug_output() {
        let secret = Secret::new("sk-ant-api03-abcdWXYZ");
        assert_eq!(format!("{secret:?}"), "Secret(<redacted>)");
        assert_eq!(secret.hint(), "WXYZ");
        assert_eq!(Secret::new("ab").hint(), "ab");
        assert_eq!(
            serde_json::to_string(&secret).unwrap(),
            "\"sk-ant-api03-abcdWXYZ\""
        );
    }
}
