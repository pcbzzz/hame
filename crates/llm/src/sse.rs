//! Reading a streamed response body as server-sent events, turned into canonical events by
//! each API format's assembler.

use std::collections::VecDeque;
use std::fmt::Display;

use bytes::Bytes;
use eventsource_stream::Eventsource;
use futures_util::{Stream, StreamExt};

use crate::provider::{ErrorKind, EventStream, LlmError};
use crate::types::Event;

/// Turns one API format's stream events into canonical events.
pub(crate) trait StreamAssembler: Send + 'static {
    /// Handles one server-sent event's data, returning the canonical events it produces.
    fn handle(&mut self, data: &str) -> Result<Vec<Event>, LlmError>;

    /// Whether the response has finished; nothing after it is read.
    fn is_done(&self) -> bool;
}

/// Reads a response body as server-sent events and turns them into canonical events, as
/// the stream is polled. Ends after the message finishes, or with the first error; a body
/// that ends before the message finished is a network error.
pub(crate) fn events<S, E, A>(body: S, assembler: A) -> EventStream
where
    S: Stream<Item = Result<Bytes, E>> + Send + 'static,
    E: Display + Send + 'static,
    A: StreamAssembler,
{
    struct Reading<R, A> {
        sse: R,
        assembler: A,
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
