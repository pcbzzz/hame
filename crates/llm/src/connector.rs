//! Turning a provider the user added into a working adapter.

use std::sync::Arc;
use std::time::Duration;

use hame_proto::control::provider::{ProviderInfo, Secret};
use hame_proto::conversation::ApiFormat;

use crate::anthropic::Anthropic;
use crate::provider::{ErrorKind, LlmError, Provider};

/// Builds adapters over one shared HTTP client, so connections to a provider's API are
/// reused across requests instead of opened for each one. Names no provider: everything
/// specific comes from the provider's definition.
#[derive(Debug, Clone)]
pub struct Connector {
    http: reqwest::Client,
}

impl Connector {
    pub fn new() -> Result<Self, LlmError> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            // Streams can run for many minutes, but providers send pings while working, so
            // a long silence means the connection is dead.
            .read_timeout(Duration::from_secs(300))
            .build()
            .map_err(|e| LlmError::new(ErrorKind::Network, format!("building HTTP client: {e}")))?;

        Ok(Self { http })
    }

    /// The adapter for `provider`'s API format, at its endpoint, using `secret`. Every block
    /// it produces is tagged with the provider's name.
    pub fn connect(
        &self,
        provider: &ProviderInfo,
        secret: Option<&Secret>,
    ) -> Result<Arc<dyn Provider>, LlmError> {
        match provider.provider_type.api() {
            ApiFormat::AnthropicMessages => {
                let key = secret.ok_or_else(|| {
                    LlmError::new(
                        ErrorKind::Authentication,
                        format!("provider `{}` has no API key", provider.name),
                    )
                })?;

                Ok(Arc::new(Anthropic::new(
                    self.http.clone(),
                    provider.url.as_deref(),
                    &provider.name,
                    key,
                )?))
            }
        }
    }
}
