//! The Anthropic Messages API adapter (plain HTTP; there's no official Rust SDK).

pub mod api;
mod error;
mod request;
mod stream;

use std::collections::VecDeque;
use std::fmt::Display;

use bytes::Bytes;
use eventsource_stream::Eventsource;
use futures_util::future::BoxFuture;
use futures_util::{FutureExt, Stream, StreamExt};
use hame_proto::control::provider::{ModelInfo, ProviderInfo, Secret};
use reqwest::header::{HeaderMap, HeaderValue};

use crate::provider::{ErrorKind, EventStream, LlmError, Provider};
use crate::types::{Completion, Event, Request};
use api::{MessagesRequest, Model, ModelsPage};
use stream::Assembler;

pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
/// The API version sent with every request. On this version, sampling parameters
/// (`temperature`, `top_p`, `top_k`) are rejected, so the adapter never sends them.
pub const API_VERSION: &str = "2026-10-21";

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

/// One provider's access to the Messages API, over the daemon's shared HTTP client.
#[derive(Debug)]
pub struct Anthropic {
    http: reqwest::Client,
    base_url: String,
    /// The provider's name, recorded on every block it produces.
    provider: String,
    /// The key as a header marked sensitive: left out of debug output and of HTTP/2's
    /// header compression tables. Sent only when the provider has one.
    api_key: Option<HeaderValue>,
}

impl Anthropic {
    /// Talks to `provider`'s endpoint (its URL, or the official one) with its key, if it
    /// has one. Whether the endpoint needs a key is its call: without one it answers with an
    /// authentication error.
    pub(crate) fn new(
        http: reqwest::Client,
        provider: &ProviderInfo,
        api_key: Option<&Secret>,
    ) -> Result<Self, LlmError> {
        let api_key = api_key
            .map(|key| {
                let mut header = HeaderValue::from_str(key.expose()).map_err(|_| {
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
            api_key,
        })
    }

    /// The key header, when the provider has a key.
    fn auth(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(key) = &self.api_key {
            headers.insert("x-api-key", key.clone());
        }

        headers
    }

    async fn start(&self, request: &Request) -> Result<EventStream, LlmError> {
        let body = serde_json::to_vec(&MessagesRequest::new(request, &self.provider)?)
            .map_err(|e| LlmError::new(ErrorKind::InvalidRequest, e.to_string()))?;
        let response = self
            .http
            .post(format!("{}/v1/messages", self.base_url))
            .headers(self.auth())
            .header("anthropic-version", API_VERSION)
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

    /// Every model the account can use, following the list's pages.
    async fn list_models(&self) -> Result<Vec<ModelInfo>, LlmError> {
        let mut models = Vec::new();
        let mut after: Option<String> = None;

        loop {
            let mut url = format!("{}/v1/models?limit=1000", self.base_url);
            if let Some(id) = &after {
                url.push_str(&format!("&after_id={id}"));
            }
            let response = self
                .http
                .get(url)
                .headers(self.auth())
                .header("anthropic-version", API_VERSION)
                .send()
                .await
                .map_err(LlmError::network)?;
            let status = response.status();
            let headers = response.headers().clone();
            let text = response.text().await.map_err(LlmError::network)?;
            if !status.is_success() {
                return Err(error::from_response(status.as_u16(), &headers, &text));
            }
            let page: ModelsPage = serde_json::from_str(&text)
                .map_err(|e| LlmError::protocol(format!("invalid model list: {e}")))?;

            models.extend(page.data.into_iter().map(Model::into_info));
            match page.last_id {
                Some(last) if page.has_more => after = Some(last),
                _ => break,
            }
        }

        Ok(models)
    }

    /// Lists one model: a call that costs nothing but needs a valid key.
    async fn verify_key(&self) -> Result<(), LlmError> {
        let response = self
            .http
            .get(format!("{}/v1/models?limit=1", self.base_url))
            .headers(self.auth())
            .header("anthropic-version", API_VERSION)
            .send()
            .await
            .map_err(LlmError::network)?;

        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let headers = response.headers().clone();
        let text = response.text().await.unwrap_or_default();

        Err(error::from_response(status.as_u16(), &headers, &text))
    }
}

impl Provider for Anthropic {
    fn stream<'a>(&'a self, request: &'a Request) -> BoxFuture<'a, Result<EventStream, LlmError>> {
        self.start(request).boxed()
    }

    fn verify(&self) -> BoxFuture<'_, Result<(), LlmError>> {
        self.verify_key().boxed()
    }

    fn models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, LlmError>> {
        self.list_models().boxed()
    }
}

/// Reads a response body as server-sent events and turns them into canonical events, as
/// the stream is polled. Ends after the message finishes, or with the first error; a body
/// that ends before the message finished is a network error.
fn events<S, E>(body: S, assembler: Assembler) -> EventStream
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: Display + Send + 'static,
{
    struct Reading<R> {
        sse: R,
        assembler: Assembler,
        pending: VecDeque<Event>,
        finished: bool,
    }

    let reading = Reading {
        sse: body.eventsource().boxed(),
        assembler,
        pending: VecDeque::new(),
        finished: false,
    };

    futures_util::stream::unfold(reading, |mut reading| async move {
        loop {
            if let Some(event) = reading.pending.pop_front() {
                return Some((Ok(event), reading));
            }
            if reading.finished {
                return None;
            }

            let failure = match reading.sse.next().await {
                Some(Ok(sse)) => match reading.assembler.handle(&sse.data) {
                    Ok(events) => {
                        reading.pending.extend(events);
                        reading.finished = reading.assembler.is_done();
                        continue;
                    }
                    Err(e) => e,
                },
                Some(Err(e)) => LlmError::network(e),
                None => LlmError::new(
                    ErrorKind::Network,
                    "stream ended before the message finished",
                ),
            };
            reading.finished = true;

            return Some((Err(failure), reading));
        }
    })
    .boxed()
}

impl Model {
    fn into_info(self) -> ModelInfo {
        let reasoning_levels = self
            .capabilities
            .and_then(|c| c.effort)
            .map(|effort| {
                effort
                    .into_iter()
                    .filter(|(_, level)| level["supported"] == true)
                    .map(|(name, _)| name)
                    .collect()
            })
            .unwrap_or_default();

        ModelInfo {
            id: self.id,
            display_name: self.display_name,
            context_window: self.max_input_tokens,
            max_output_tokens: self.max_tokens,
            reasoning_levels,
        }
    }
}
