//! Building a provider for a credential.

use std::sync::Arc;
use std::time::Duration;

use hame_proto::control::credential::Secret;

use crate::anthropic::Anthropic;
use crate::provider::{ErrorKind, LlmError, Provider};
use crate::types::ProviderId;

/// Builds providers over one shared HTTP client, so connections to a provider's API are
/// reused across requests instead of opened for each one.
#[derive(Debug, Clone)]
pub struct Providers {
    http: reqwest::Client,
    anthropic_url: String,
}

impl Providers {
    /// `anthropic_url` is where Anthropic requests go (normally
    /// [`crate::anthropic::DEFAULT_BASE_URL`]).
    pub fn new(anthropic_url: impl Into<String>) -> Result<Self, LlmError> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            // Streams can run for many minutes, but providers send pings while working, so
            // a long silence means the connection is dead.
            .read_timeout(Duration::from_secs(300))
            .build()
            .map_err(|e| LlmError::new(ErrorKind::Network, format!("building HTTP client: {e}")))?;

        Ok(Self {
            http,
            anthropic_url: anthropic_url.into(),
        })
    }

    /// A provider using `secret`, recording `credential` on every block it produces.
    pub fn connect(
        &self,
        provider: ProviderId,
        credential: &str,
        secret: &Secret,
    ) -> Result<Arc<dyn Provider>, LlmError> {
        match provider {
            ProviderId::Anthropic => Ok(Arc::new(Anthropic::new(
                self.http.clone(),
                &self.anthropic_url,
                credential,
                secret,
            )?)),
        }
    }
}
