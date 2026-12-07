//! Provider calls: check a provider accepts its secret, record it in the store, and keep the
//! secret in the secret store, under the provider's name. Secrets never leave the daemon.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hame_llm::{Connector, Provider};
use hame_proto::control::provider::{
    ModelInfo, ProviderAdd, ProviderInfo, ProviderModelList, Secret,
};
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_store::Store;
use tracing::{info, warn};

use crate::secrets::{SecretError, SecretStore};

/// How long a provider's model list is trusted before it's fetched again. New releases are
/// also picked up sooner, when a session names a model the list lacks.
const MODEL_LIST_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug)]
pub struct ProviderService {
    store: Arc<Store>,
    secrets: Arc<dyn SecretStore>,
    connector: Connector,
}

impl ProviderService {
    pub fn new(store: Arc<Store>, secrets: Arc<dyn SecretStore>, connector: Connector) -> Self {
        Self {
            store,
            secrets,
            connector,
        }
    }

    pub async fn add(&self, params: ProviderAdd) -> Result<ProviderInfo, ErrorBody> {
        let name = params.name().to_string();
        let valid_name = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if !valid_name {
            return Err(invalid(format!(
                "`{name}` can't be a provider name: use lowercase letters, digits, `-` and `_`"
            )));
        }
        // Whether an endpoint needs a key is its call: verifying asks it.
        let secret = params.secret.filter(|s| !s.expose().trim().is_empty());
        let provider = ProviderInfo {
            name: name.clone(),
            provider_type: params.provider_type,
            url: params.url,
            hint: secret.as_ref().map(Secret::hint),
            added_at: 0,
        };
        if params.verify {
            self.verify(&provider, secret.as_ref()).await?;
        }

        let added = self
            .store
            .write(move |tx| {
                tx.providers().add(
                    &provider.name,
                    provider.provider_type,
                    provider.url.as_deref(),
                    provider.hint.as_deref(),
                )
            })
            .await?;
        if let Some(secret) = secret
            && let Err(e) = self.blocking_set(&name, secret).await
        {
            // Don't leave a provider whose secret was never stored.
            let _ = self
                .store
                .write(move |tx| tx.providers().remove(&name))
                .await;
            return Err(secret_error(e));
        }
        info!(name = %added.name, provider_type = added.provider_type.as_str(), "provider added");
        if let Ok((_, adapter)) = self.connect(&added.name).await {
            let _ = self.refresh_models(&added.name, &*adapter).await;
        }

        Ok(added)
    }

    pub async fn list(&self) -> Result<Vec<ProviderInfo>, ErrorBody> {
        Ok(self.store.read(|tx| tx.providers().list()).await?)
    }

    /// Removes a provider and its secret.
    pub async fn remove(&self, name: String) -> Result<ProviderInfo, ErrorBody> {
        let removed = {
            let name = name.clone();
            self.store
                .write(move |tx| tx.providers().remove(&name))
                .await?
        };
        let secrets = Arc::clone(&self.secrets);
        tokio::task::spawn_blocking(move || secrets.delete(&name))
            .await
            .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?
            .map_err(secret_error)?;
        info!(name = %removed.name, "provider removed");

        Ok(removed)
    }

    /// The provider named `name`, with an adapter ready to use. The secret stays in the
    /// daemon.
    pub async fn connect(&self, name: &str) -> Result<(ProviderInfo, Arc<dyn Provider>), String> {
        let lookup = name.to_string();
        let provider = self
            .store
            .read(move |tx| tx.providers().get(&lookup))
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("there's no provider named `{name}`"))?;
        let secrets = Arc::clone(&self.secrets);
        let key = provider.name.clone();
        let secret = tokio::task::spawn_blocking(move || secrets.get(&key))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;

        let adapter = self
            .connector
            .connect(&provider, secret.as_ref())
            .map_err(|e| e.message)?;

        Ok((provider, adapter))
    }

    /// What `provider`'s API reports about `model`. The cached list is used while it's fresh
    /// and has the model; otherwise it's fetched again, falling back to the cache if the
    /// provider can't be reached.
    pub async fn model(
        &self,
        provider: &str,
        adapter: &dyn Provider,
        model: &str,
    ) -> Result<Option<ModelInfo>, String> {
        let (cached, fetched_at) = {
            let (provider, model) = (provider.to_string(), model.to_string());
            self.store
                .read(move |tx| {
                    Ok((
                        tx.models().get(&provider, &model)?,
                        tx.models().fetched_at(&provider)?,
                    ))
                })
                .await
                .map_err(|e| e.to_string())?
        };
        let fresh = fetched_at.is_some_and(|t| now_ms() - t < MODEL_LIST_TTL.as_millis() as i64);
        if fresh && cached.is_some() {
            return Ok(cached);
        }

        match self.refresh_models(provider, adapter).await {
            Ok(models) => Ok(models.into_iter().find(|m| m.id == model)),
            Err(e) => {
                warn!(provider, error = %e, "couldn't refresh the model list; using the cached one");
                Ok(cached)
            }
        }
    }

    /// Every provider's models: the cached list while it's fresh, otherwise fetched again,
    /// falling back to the cache if the provider can't be reached.
    pub async fn all_models(&self) -> Result<Vec<ProviderModelList>, ErrorBody> {
        let mut lists = Vec::new();
        for provider in self.list().await? {
            let listed = match self.connect(&provider.name).await {
                Ok((_, adapter)) => self.models(&provider.name, &*adapter).await,
                Err(e) => Err(e),
            };
            let (models, error) = match listed {
                Ok(models) => (models, None),
                Err(e) => (Vec::new(), Some(e)),
            };
            lists.push(ProviderModelList {
                default_model: provider.provider_type.default_model().to_string(),
                provider: provider.name,
                models,
                error,
            });
        }

        Ok(lists)
    }

    async fn models(
        &self,
        provider: &str,
        adapter: &dyn Provider,
    ) -> Result<Vec<ModelInfo>, String> {
        let (cached, fetched_at) = {
            let provider = provider.to_string();
            self.store
                .read(move |tx| {
                    Ok((
                        tx.models().list(&provider)?,
                        tx.models().fetched_at(&provider)?,
                    ))
                })
                .await
                .map_err(|e| e.to_string())?
        };
        let fresh = fetched_at.is_some_and(|t| now_ms() - t < MODEL_LIST_TTL.as_millis() as i64);
        if fresh {
            return Ok(cached);
        }

        match self.refresh_models(provider, adapter).await {
            Ok(models) => Ok(models),
            Err(e) if !cached.is_empty() => {
                warn!(provider, error = %e, "couldn't refresh the model list; using the cached one");
                Ok(cached)
            }
            Err(e) => Err(e),
        }
    }

    /// Fetches `provider`'s model list and caches it.
    async fn refresh_models(
        &self,
        provider: &str,
        adapter: &dyn Provider,
    ) -> Result<Vec<ModelInfo>, String> {
        let models = adapter.models().await.map_err(|e| e.message)?;
        let (name, cached) = (provider.to_string(), models.clone());
        self.store
            .write(move |tx| tx.models().replace(&name, &cached))
            .await
            .map_err(|e| e.to_string())?;

        Ok(models)
    }

    async fn blocking_set(&self, name: &str, secret: Secret) -> Result<(), SecretError> {
        let secrets = Arc::clone(&self.secrets);
        let name = name.to_string();

        tokio::task::spawn_blocking(move || secrets.set(&name, &secret))
            .await
            .unwrap_or_else(|e| {
                Err(SecretError::Keychain(format!(
                    "secret store task failed: {e}"
                )))
            })
    }

    async fn verify(
        &self,
        provider: &ProviderInfo,
        secret: Option<&Secret>,
    ) -> Result<(), ErrorBody> {
        let kind = provider.provider_type.display_name();
        let adapter = self
            .connector
            .connect(provider, secret)
            .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.message))?;

        match adapter.verify().await {
            Ok(()) => Ok(()),
            Err(e) if e.retryable() => Err(ErrorBody::new(
                ErrorCode::Unavailable,
                format!(
                    "couldn't check the key with {kind} ({}); try again, or add it without checking",
                    e.message
                ),
            )),
            Err(e) => Err(ErrorBody::new(
                ErrorCode::CredentialRejected,
                format!("{kind} rejected the key: {}", e.message),
            )),
        }
    }
}

fn invalid(message: String) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidParams, message)
}

fn secret_error(e: SecretError) -> ErrorBody {
    warn!(error = %e, "secret store error");
    ErrorBody::new(
        ErrorCode::Internal,
        format!("storing the secret failed: {e}"),
    )
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
