//! The OpenAI Responses API adapter (plain HTTP), used statelessly: nothing is stored on
//! OpenAI's side, and each request carries the whole history.

pub mod api;
mod error;
mod request;
mod stream;

use bytes::Bytes;
use futures_util::future::BoxFuture;
use futures_util::{FutureExt, StreamExt};
use hame_proto::control::provider::{ModelInfo, ProviderInfo, Secret};
use reqwest::header::{HeaderMap, HeaderValue};

use crate::provider::{ErrorKind, EventStream, LlmError, Provider};
use crate::sse::events;
use crate::types::{Completion, Event, Request};
use api::{ModelList, ResponsesRequest};
use stream::Assembler;

pub const DEFAULT_BASE_URL: &str = "https://api.openai.com";

/// Assembles a complete stream body (e.g. a recording) into its finished response, the
/// same way the live adapter does. Blocks are tagged with `model` and `provider`.
pub async fn assemble(body: &[u8], model: &str, provider: &str) -> Result<Completion, LlmError> {
    let chunk = Bytes::copy_from_slice(body);
    let mut events = events(
        futures_util::stream::iter([Ok::<_, std::io::Error>(chunk)]),
        Assembler::new(model, provider),
    );

    while let Some(event) = events.next().await {
        if let Event::Done(completion) = event? {
            return Ok(completion);
        }
    }
    unreachable!("the event stream ends with Done or an error")
}

/// One provider's access to the Responses API, over the daemon's shared HTTP client.
#[derive(Debug)]
pub struct OpenAi {
    http: reqwest::Client,
    base_url: String,
    /// The provider's name, recorded on every block it produces.
    provider: String,
    /// `Bearer <key>` marked sensitive: left out of debug output and of HTTP/2's header
    /// compression tables. Sent only when the provider has a key.
    authorization: Option<HeaderValue>,
}

impl OpenAi {
    /// Talks to `provider`'s endpoint (its URL, or the official one) with its key, if it
    /// has one.
    pub(crate) fn new(
        http: reqwest::Client,
        provider: &ProviderInfo,
        api_key: Option<&Secret>,
    ) -> Result<Self, LlmError> {
        let authorization = api_key
            .map(|key| {
                let mut header = HeaderValue::from_str(&format!("Bearer {}", key.expose()))
                    .map_err(|_| {
                        LlmError::new(
                            ErrorKind::Authentication,
                            "the API key has characters a header can't carry",
                        )
                    })?;
                header.set_sensitive(true);

                Ok::<_, LlmError>(header)
            })
            .transpose()?;

        Ok(Self {
            http,
            base_url: provider
                .url
                .as_deref()
                .unwrap_or(DEFAULT_BASE_URL)
                .trim_end_matches('/')
                .to_string(),
            provider: provider.name.clone(),
            authorization,
        })
    }

    /// The authorization header, when the provider has a key.
    fn auth(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = &self.authorization {
            headers.insert("authorization", value.clone());
        }

        headers
    }

    async fn start(&self, request: &Request) -> Result<EventStream, LlmError> {
        let body = serde_json::to_vec(&ResponsesRequest::new(request, &self.provider)?)
            .map_err(|e| LlmError::new(ErrorKind::InvalidRequest, e.to_string()))?;
        let response = self
            .http
            .post(format!("{}/v1/responses", self.base_url))
            .headers(self.auth())
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(body)
            .send()
            .await
            .map_err(LlmError::network)?;

        let status = response.status();
        if !status.is_success() {
            let headers = response.headers().clone();
            let text = response.text().await.unwrap_or_default();
            return Err(error::from_response(status.as_u16(), &headers, &text));
        }

        Ok(events(
            response.bytes_stream(),
            Assembler::new(request.model.clone(), self.provider.clone()),
        ))
    }

    /// The model list: ids only, so limits and reasoning levels stay unknown.
    async fn list_models(&self) -> Result<Vec<ModelInfo>, LlmError> {
        let response = self
            .http
            .get(format!("{}/v1/models", self.base_url))
            .headers(self.auth())
            .send()
            .await
            .map_err(LlmError::network)?;
        let status = response.status();
        let headers = response.headers().clone();
        let text = response.text().await.map_err(LlmError::network)?;
        if !status.is_success() {
            return Err(error::from_response(status.as_u16(), &headers, &text));
        }
        let list: ModelList = serde_json::from_str(&text)
            .map_err(|e| LlmError::protocol(format!("invalid model list: {e}")))?;

        Ok(list
            .data
            .into_iter()
            .map(|model| ModelInfo {
                display_name: model.id.clone(),
                id: model.id,
                context_window: None,
                max_output_tokens: None,
                reasoning_levels: Vec::new(),
            })
            .collect())
    }
}

impl Provider for OpenAi {
    fn stream<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<EventStream, LlmError>> {
        self.start(request).boxed()
    }

    /// Listing models costs nothing but needs a valid key.
    fn verify(&self) -> BoxFuture<'_, Result<(), LlmError>> {
        async { self.list_models().await.map(|_| ()) }.boxed()
    }

    fn models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, LlmError>> {
        self.list_models().boxed()
    }
}
