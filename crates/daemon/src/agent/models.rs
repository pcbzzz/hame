//! Choosing the model, reasoning level and provider for a turn, from the config that
//! applies in the session's folder and the providers added.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use hame_llm::Provider;

use crate::config::ConfigService;
use crate::providers::ProviderService;

/// Used when the provider doesn't report a model's output limit.
const DEFAULT_MAX_TOKENS: u32 = 32_000;

/// Everything a turn needs to call a model.
pub(crate) struct ModelChoice {
    /// `provider/model`, as recorded in the session's events.
    pub name: String,
    /// The provider's own model id, as sent in requests.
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

/// The real source: config for the model and reasoning level, the providers added for the
/// rest.
pub(crate) struct ConfiguredModels {
    pub config: Arc<ConfigService>,
    pub providers: Arc<ProviderService>,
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
            let name = match settings.model {
                Some(model) => model.value,
                None => self.default_model().await?,
            };
            let (provider_name, model) = name
                .split_once('/')
                .ok_or_else(|| format!("model `{name}` should be written as provider/model"))?;

            let (_, adapter) = self.providers.connect(provider_name).await?;
            let info = self
                .providers
                .model(provider_name, &*adapter, model)
                .await?;

            Ok(ModelChoice {
                max_tokens: info
                    .and_then(|m| m.max_output_tokens)
                    .unwrap_or(DEFAULT_MAX_TOKENS),
                model: model.to_string(),
                reasoning: settings.reasoning.map(|r| r.value),
                provider: adapter,
                name,
            })
        })
    }
}

impl ConfiguredModels {
    /// The first provider's default model, when config chooses none.
    async fn default_model(&self) -> Result<String, String> {
        let providers = self.providers.list().await.map_err(|e| e.message)?;
        let first = providers
            .first()
            .ok_or("no provider has been added; add one with `hame provider add anthropic`")?;

        Ok(format!(
            "{}/{}",
            first.name,
            first.provider_type.default_model()
        ))
    }
}
