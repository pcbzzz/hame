//! Choosing the model, reasoning level and provider for a turn, from the config that
//! applies in the session's folder and the stored credentials.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use harness_llm::Provider;
use harness_llm::anthropic::{Anthropic, AnthropicConfig, ApiKey};
use harness_llm::catalog;
use harness_proto::conversation::ProviderId;

use crate::config::ConfigService;
use crate::credentials::Credentials;

/// Used when the model isn't in the catalog.
const DEFAULT_MAX_TOKENS: u32 = 32_000;

/// Everything a turn needs to call a model.
pub(crate) struct ModelChoice {
    pub model: String,
    pub reasoning: Option<String>,
    pub max_tokens: u32,
    pub provider: Arc<dyn Provider>,
}

pub(crate) type ChoiceFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ModelChoice, String>> + Send + 'a>>;

/// Picks the model for a turn. An interface so tests can supply a scripted model.
pub(crate) trait ModelSource: Send + Sync {
    fn choose<'a>(&'a self, working_dir: &'a str) -> ChoiceFuture<'a>;
}

/// The real source: config for the model and reasoning level, the credential store for
/// the key.
pub(crate) struct ConfiguredModels {
    pub config: Arc<ConfigService>,
    pub credentials: Arc<Credentials>,
}

impl ModelSource for ConfiguredModels {
    fn choose<'a>(&'a self, working_dir: &'a str) -> ChoiceFuture<'a> {
        Box::pin(async move {
            let (resolution, _) = self
                .config
                .resolve(working_dir)
                .await
                .map_err(|e| e.message)?;
            let settings = resolution.settings;
            let model = settings.model.value;
            let info = catalog::find(&model);
            let provider = match info.map(|m| m.provider) {
                Some(ProviderId::Anthropic) => "anthropic",
                None if model.starts_with("claude-") => "anthropic",
                None => return Err(format!("unknown model `{model}`")),
            };
            let chosen = settings.credentials.get(provider).map(|c| c.value.as_str());
            let (credential, secret) = self.credentials.for_provider(provider, chosen).await?;
            let mut config = AnthropicConfig::new(ApiKey::new(secret.expose()), credential.id);
            config.base_url = self.credentials.anthropic_base_url().to_string();
            let adapter = Anthropic::new(config).map_err(|e| e.message)?;
            Ok(ModelChoice {
                max_tokens: info.map_or(DEFAULT_MAX_TOKENS, |m| m.max_output_tokens),
                reasoning: settings.reasoning.map(|r| r.value),
                model,
                provider: Arc::new(adapter),
            })
        })
    }
}
