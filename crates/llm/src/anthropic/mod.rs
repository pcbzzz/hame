//! The Anthropic Messages API adapter (plain HTTP; there's no official Rust SDK).

mod error;
pub mod request;
mod stream;

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use harness_proto::control::credential::Secret;
use reqwest::header::HeaderValue;
use tokio::sync::mpsc;

use crate::provider::{ErrorKind, EventStream, LlmError, Provider};
use crate::sse::SseParser;
use crate::types::{Completion, Event, ProviderId, Request};

pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
/// The API version sent with every request. On this version, sampling parameters
/// (`temperature`, `top_p`, `top_k`) are rejected, so the adapter never sends them.
pub const API_VERSION: &str = "2026-10-21";

/// Events buffered between the HTTP reader and the consumer.
const EVENT_BUFFER: usize = 256;

/// Assembles a complete stream body (e.g. a recording) into its finished response, the
/// same way the live adapter does. Blocks are tagged with `model` and `credential`.
pub fn assemble(body: &[u8], model: &str, credential: &str) -> Result<Completion, LlmError> {
    let mut assembler = stream::Assembler::new(model, credential);
    for sse in SseParser::new().feed(body) {
        for event in assembler.handle(&sse)? {
            if let Event::Done(completion) = event {
                return Ok(completion);
            }
        }
    }
    Err(LlmError::new(
        ErrorKind::Network,
        "stream ended before the message finished",
    ))
}

#[derive(Debug, Clone)]
pub struct AnthropicConfig {
    pub api_key: Secret,
    /// Which credential this is, recorded on every block it produces.
    pub credential: String,
    pub base_url: String,
}

impl AnthropicConfig {
    pub fn new(api_key: Secret, credential: impl Into<String>) -> Self {
        Self {
            api_key,
            credential: credential.into(),
            base_url: DEFAULT_BASE_URL.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Anthropic {
    client: reqwest::Client,
    config: AnthropicConfig,
    /// The key as a header marked sensitive: left out of debug output and of HTTP/2's
    /// header compression tables.
    api_key: HeaderValue,
}

impl Anthropic {
    pub fn new(config: AnthropicConfig) -> Result<Self, LlmError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            // Streams can run for many minutes, but the API sends pings while working, so a
            // long silence means the connection is dead.
            .read_timeout(Duration::from_secs(300))
            .build()
            .map_err(|e| LlmError::new(ErrorKind::Network, format!("building HTTP client: {e}")))?;
        let mut api_key = HeaderValue::from_str(config.api_key.expose()).map_err(|_| {
            LlmError::new(
                ErrorKind::Authentication,
                "the API key has characters a header can't carry",
            )
        })?;
        api_key.set_sensitive(true);

        Ok(Self {
            client,
            config,
            api_key,
        })
    }

    /// Checks that the key works, with a call that costs nothing (listing one model).
    pub async fn verify_key(&self) -> Result<(), LlmError> {
        let url = format!(
            "{}/v1/models?limit=1",
            self.config.base_url.trim_end_matches('/')
        );
        let response = self
            .client
            .get(url)
            .header("x-api-key", self.api_key.clone())
            .header("anthropic-version", API_VERSION)
            .send()
            .await
            .map_err(network)?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let headers = response.headers().clone();
        let text = response.text().await.unwrap_or_default();
        Err(error::from_response(status.as_u16(), &headers, &text))
    }

    async fn start(&self, request: &Request) -> Result<EventStream, LlmError> {
        let body = request::body(request, &self.config.credential)?;
        let url = format!("{}/v1/messages", self.config.base_url.trim_end_matches('/'));
        let response = self
            .client
            .post(url)
            .header("x-api-key", self.api_key.clone())
            .header("anthropic-version", API_VERSION)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .body(body.to_string())
            .send()
            .await
            .map_err(network)?;

        let status = response.status();
        if !status.is_success() {
            let headers = response.headers().clone();
            let text = response.text().await.unwrap_or_default();
            return Err(error::from_response(status.as_u16(), &headers, &text));
        }

        let (tx, rx) = mpsc::channel(EVENT_BUFFER);
        let assembler =
            stream::Assembler::new(request.model.clone(), self.config.credential.clone());
        tokio::spawn(pump(response, assembler, tx));
        Ok(rx)
    }
}

impl Provider for Anthropic {
    fn id(&self) -> ProviderId {
        ProviderId::Anthropic
    }

    fn stream<'a>(
        &'a self,
        request: &'a Request,
    ) -> Pin<Box<dyn Future<Output = Result<EventStream, LlmError>> + Send + 'a>> {
        Box::pin(self.start(request))
    }
}

/// Reads the HTTP body, parses events, and forwards them until the message ends, an error
/// occurs, or the consumer drops the stream (which drops the response, closing it).
async fn pump(
    mut response: reqwest::Response,
    mut assembler: stream::Assembler,
    tx: mpsc::Sender<Result<Event, LlmError>>,
) {
    let mut parser = SseParser::new();
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(e) => {
                let _ = tx.send(Err(network(e))).await;
                return;
            }
        };
        for sse in parser.feed(&chunk) {
            match assembler.handle(&sse) {
                Ok(events) => {
                    for event in events {
                        if tx.send(Ok(event)).await.is_err() {
                            return; // consumer is gone
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    return;
                }
            }
            if assembler.is_done() {
                return;
            }
        }
    }
    if !assembler.is_done() {
        let _ = tx
            .send(Err(LlmError::new(
                ErrorKind::Network,
                "stream ended before the message finished",
            )))
            .await;
    }
}

fn network(e: reqwest::Error) -> LlmError {
    LlmError::new(ErrorKind::Network, e.to_string())
}
