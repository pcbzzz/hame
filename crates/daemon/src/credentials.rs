//! Credential calls: check a key with its provider, record its metadata in the store, and
//! keep the secret in the secret store. Secrets never leave the daemon.

use std::sync::Arc;

use harness_llm::anthropic::{Anthropic, AnthropicConfig, ApiKey};
use harness_proto::credential::{CredentialId, CredentialInfo, Secret};
use harness_proto::message::{CredentialAddParams, ErrorBody, ErrorCode};
use harness_store::{Store, StoreError};
use tracing::{info, warn};

use crate::secrets::{SecretError, SecretStore};

/// Providers credentials can be added for.
const PROVIDERS: &[&str] = &["anthropic"];

#[derive(Debug)]
pub struct Credentials {
    store: Store,
    secrets: Arc<dyn SecretStore>,
    /// Where keys are checked. `HARNESS_ANTHROPIC_BASE_URL` overrides it (for tests).
    anthropic_base_url: String,
}

impl Credentials {
    pub fn new(store: Store, secrets: Box<dyn SecretStore>) -> Self {
        Self {
            store,
            secrets: Arc::from(secrets),
            anthropic_base_url: std::env::var("HARNESS_ANTHROPIC_BASE_URL")
                .unwrap_or_else(|_| harness_llm::anthropic::DEFAULT_BASE_URL.to_string()),
        }
    }

    pub async fn add(&self, params: CredentialAddParams) -> Result<CredentialInfo, ErrorBody> {
        if !PROVIDERS.contains(&params.provider.as_str()) {
            return Err(ErrorBody::new(
                ErrorCode::InvalidParams,
                format!(
                    "unknown provider `{}` (supported: {})",
                    params.provider,
                    PROVIDERS.join(", ")
                ),
            ));
        }
        if params.secret.expose().trim().is_empty() {
            return Err(ErrorBody::new(ErrorCode::InvalidParams, "the key is empty"));
        }
        if params.verify {
            self.verify(&params.provider, &params.secret).await?;
        }

        let info = self
            .store
            .add_credential(params.provider, params.label, params.secret.hint())
            .await
            .map_err(store_error)?;
        if let Err(e) = self.blocking_set(&info.id, params.secret).await {
            // Don't leave metadata pointing at a secret that was never stored.
            let _ = self.store.remove_credential(info.id.clone()).await;
            return Err(secret_error(e));
        }
        info!(id = %info.id, provider = %info.provider, "credential added");
        Ok(info)
    }

    pub async fn list(&self) -> Result<Vec<CredentialInfo>, ErrorBody> {
        self.store.list_credentials().await.map_err(store_error)
    }

    pub async fn remove(&self, id: CredentialId) -> Result<CredentialInfo, ErrorBody> {
        if self
            .store
            .credential(id.clone())
            .await
            .map_err(store_error)?
            .is_none()
        {
            return Err(not_found(&id));
        }
        let secrets = Arc::clone(&self.secrets);
        let key = id.clone();
        tokio::task::spawn_blocking(move || secrets.delete(&key))
            .await
            .map_err(join_error)?
            .map_err(secret_error)?;
        let removed = self
            .store
            .remove_credential(id)
            .await
            .map_err(store_error)?;
        info!(id = %removed.id, "credential removed");
        Ok(removed)
    }

    pub async fn set_default(&self, id: CredentialId) -> Result<CredentialInfo, ErrorBody> {
        self.store
            .set_default_credential(id)
            .await
            .map_err(store_error)
    }

    /// The credential to use for `provider`: `chosen` if given (from config), otherwise
    /// the provider's default. Returns its metadata and secret; the secret stays in the
    /// daemon.
    pub async fn for_provider(
        &self,
        provider: &str,
        chosen: Option<&str>,
    ) -> Result<(CredentialInfo, Secret), String> {
        let all = self
            .store
            .list_credentials()
            .await
            .map_err(|e| e.to_string())?;
        let info = match chosen {
            Some(id) => all
                .into_iter()
                .find(|c| c.id == id && c.provider == provider)
                .ok_or_else(|| format!("the configured {provider} credential `{id}` doesn't exist"))?,
            None => all
                .into_iter()
                .find(|c| c.provider == provider && c.is_default)
                .ok_or_else(|| {
                    format!(
                        "there's no {provider} credential; add one with `harness credential add {provider}`"
                    )
                })?,
        };
        let secrets = Arc::clone(&self.secrets);
        let id = info.id.clone();
        let secret = tokio::task::spawn_blocking(move || secrets.get(&id))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("the secret for credential `{}` is missing", info.id))?;
        Ok((info, secret))
    }

    /// Where Anthropic requests go.
    pub fn anthropic_base_url(&self) -> &str {
        &self.anthropic_base_url
    }

    async fn blocking_set(&self, id: &str, secret: Secret) -> Result<(), SecretError> {
        let secrets = Arc::clone(&self.secrets);
        let id = id.to_string();
        tokio::task::spawn_blocking(move || secrets.set(&id, &secret))
            .await
            .unwrap_or_else(|e| {
                Err(SecretError::Keychain(format!(
                    "secret store task failed: {e}"
                )))
            })
    }

    async fn verify(&self, provider: &str, secret: &Secret) -> Result<(), ErrorBody> {
        debug_assert_eq!(provider, "anthropic");
        let mut config = AnthropicConfig::new(ApiKey::new(secret.expose()), "verify");
        config.base_url.clone_from(&self.anthropic_base_url);
        let adapter =
            Anthropic::new(config).map_err(|e| ErrorBody::new(ErrorCode::Internal, e.message))?;
        match adapter.verify_key().await {
            Ok(()) => Ok(()),
            Err(e) if e.retryable() => Err(ErrorBody::new(
                ErrorCode::Unavailable,
                format!(
                    "couldn't check the key with Anthropic ({}); try again, or add it without checking",
                    e.message
                ),
            )),
            Err(e) => Err(ErrorBody::new(
                ErrorCode::CredentialRejected,
                format!("Anthropic rejected the key: {}", e.message),
            )),
        }
    }
}

fn not_found(id: &str) -> ErrorBody {
    ErrorBody::new(ErrorCode::NotFound, format!("credential {id} not found"))
}

fn store_error(e: StoreError) -> ErrorBody {
    match e {
        StoreError::CredentialNotFound(id) => not_found(&id),
        other => {
            warn!(error = %other, "store error");
            ErrorBody::new(ErrorCode::Internal, other.to_string())
        }
    }
}

fn secret_error(e: SecretError) -> ErrorBody {
    warn!(error = %e, "secret store error");
    ErrorBody::new(
        ErrorCode::Internal,
        format!("storing the secret failed: {e}"),
    )
}

fn join_error(e: tokio::task::JoinError) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::Internal,
        format!("secret store task failed: {e}"),
    )
}
