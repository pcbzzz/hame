//! Credential calls: check a key with its provider, record its metadata in the store, and
//! keep the secret in the secret store. Secrets never leave the daemon.

use std::sync::Arc;

use hame_llm::{Provider, ProviderId, Providers};
use hame_proto::control::credential::CredentialAdd;
use hame_proto::control::credential::{CredentialId, CredentialInfo, Secret};
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_store::Store;
use tracing::{info, warn};

use crate::secrets::{SecretError, SecretStore};

#[derive(Debug)]
pub struct Credentials {
    store: Arc<Store>,
    secrets: Arc<dyn SecretStore>,
    providers: Providers,
}

impl Credentials {
    pub fn new(store: Arc<Store>, secrets: Box<dyn SecretStore>, providers: Providers) -> Self {
        Self {
            store,
            secrets: Arc::from(secrets),
            providers,
        }
    }

    pub async fn add(&self, params: CredentialAdd) -> Result<CredentialInfo, ErrorBody> {
        let Some(provider) = ProviderId::parse(&params.provider) else {
            let supported: Vec<_> = ProviderId::ALL.iter().map(|p| p.as_str()).collect();
            return Err(ErrorBody::new(
                ErrorCode::InvalidParams,
                format!(
                    "unknown provider `{}` (supported: {})",
                    params.provider,
                    supported.join(", ")
                ),
            ));
        };
        if params.secret.expose().trim().is_empty() {
            return Err(ErrorBody::new(ErrorCode::InvalidParams, "the key is empty"));
        }
        if params.verify {
            self.verify(provider, &params.secret).await?;
        }

        let hint = params.secret.hint();
        let info = self
            .store
            .write(move |w| w.credentials().add(&params.provider, params.label, &hint))
            .await
            .map_err(ErrorBody::from)?;
        if let Err(e) = self.blocking_set(&info.id, params.secret).await {
            // Don't leave metadata pointing at a secret that was never stored.
            let id = info.id.clone();
            let _ = self.store.write(move |w| w.credentials().remove(&id)).await;
            return Err(secret_error(e));
        }
        info!(id = %info.id, provider = %info.provider, "credential added");
        Ok(info)
    }

    pub async fn list(&self) -> Result<Vec<CredentialInfo>, ErrorBody> {
        self.store
            .read(move |r| r.credentials().list())
            .await
            .map_err(ErrorBody::from)
    }

    pub async fn remove(&self, id: CredentialId) -> Result<CredentialInfo, ErrorBody> {
        let lookup = id.clone();
        if self
            .store
            .read(move |r| r.credentials().get(&lookup))
            .await
            .map_err(ErrorBody::from)?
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
            .write(move |w| w.credentials().remove(&id))
            .await
            .map_err(ErrorBody::from)?;
        info!(id = %removed.id, "credential removed");
        Ok(removed)
    }

    pub async fn set_default(&self, id: CredentialId) -> Result<CredentialInfo, ErrorBody> {
        self.store
            .write(move |w| w.credentials().set_default(&id))
            .await
            .map_err(ErrorBody::from)
    }

    /// A provider using the credential for it: `chosen` if given (from config), otherwise
    /// the provider's default. The secret stays in the daemon.
    pub async fn connect(
        &self,
        provider: ProviderId,
        chosen: Option<&str>,
    ) -> Result<Arc<dyn Provider>, String> {
        let (info, secret) = self.for_provider(provider.as_str(), chosen).await?;

        self.providers
            .connect(provider, &info.id, &secret)
            .map_err(|e| e.message)
    }

    async fn for_provider(
        &self,
        provider: &str,
        chosen: Option<&str>,
    ) -> Result<(CredentialInfo, Secret), String> {
        let all = self
            .store
            .read(move |r| r.credentials().list())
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
                        "there's no {provider} credential; add one with `hame credential add {provider}`"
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

    async fn verify(&self, provider: ProviderId, secret: &Secret) -> Result<(), ErrorBody> {
        let adapter = self
            .providers
            .connect(provider, "verify", secret)
            .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.message))?;

        match adapter.verify().await {
            Ok(()) => Ok(()),
            Err(e) if e.retryable() => Err(ErrorBody::new(
                ErrorCode::Unavailable,
                format!(
                    "couldn't check the key with {} ({}); try again, or add it without checking",
                    provider.name(),
                    e.message
                ),
            )),
            Err(e) => Err(ErrorBody::new(
                ErrorCode::CredentialRejected,
                format!("{} rejected the key: {}", provider.name(), e.message),
            )),
        }
    }
}

fn not_found(id: &str) -> ErrorBody {
    ErrorBody::new(ErrorCode::NotFound, format!("credential {id} not found"))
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
