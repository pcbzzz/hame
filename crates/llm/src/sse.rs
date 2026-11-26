//! A minimal Server-Sent Events parser: feed it bytes as they arrive, get complete events.
//!
//! Follows the parts of the SSE format providers use: `event:` and `data:` fields,
//! multi-line data, `:` comment lines, CRLF or LF line endings, and events split across
//! arbitrary chunk boundaries.

/// One dispatched event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event:` field; "message" when absent, as the format specifies.
    pub event: String,
    pub data: String,
}

#[derive(Debug, Default)]
pub struct SseParser {
    buffer: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds bytes and returns every event they complete.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(newline) = self.buffer.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buffer.drain(..=newline).collect();
            line.pop(); // '\n'
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line);
            if let Some(event) = self.line(&line) {
                events.push(event);
            }
        }
        events
    }

    fn line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return None; // comment / keep-alive
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => self.data.push(value.to_string()),
            _ => {} // id, retry and unknown fields aren't used
        }
        None
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        let event = self.event.take();
        if self.data.is_empty() {
            return None;
        }
        let data = std::mem::take(&mut self.data).join("\n");
        Some(SseEvent {
            event: event.unwrap_or_else(|| "message".to_string()),
            data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_all(input: &[u8]) -> Vec<SseEvent> {
        SseParser::new().feed(input)
    }

    fn ev(event: &str, data: &str) -> SseEvent {
        SseEvent {
            event: event.into(),
            data: data.into(),
        }
    }

    #[test]
    fn basic_events() {
        let input = b"event: a\ndata: {\"x\":1}\n\nevent: b\ndata: two\n\n";
        assert_eq!(parse_all(input), vec![ev("a", "{\"x\":1}"), ev("b", "two")]);
    }

    #[test]
    fn every_split_point_gives_the_same_events() {
        let input = b"event: message_start\r\ndata: {\"a\": 1}\r\n\r\n: ping\n\nevent: delta\ndata: line one\ndata: line two\n\n";
        let expected = parse_all(input);
        assert_eq!(expected.len(), 2);
        for split in 0..input.len() {
            let mut parser = SseParser::new();
            let mut events = parser.feed(&input[..split]);
            events.extend(parser.feed(&input[split..]));
            assert_eq!(events, expected, "split at {split}");
        }
        // And one byte at a time.
        let mut parser = SseParser::new();
        let events: Vec<_> = input.iter().flat_map(|b| parser.feed(&[*b])).collect();
        assert_eq!(events, expected);
    }

    #[test]
    fn multi_line_data_joins_with_newlines() {
        assert_eq!(
            parse_all(b"data: a\ndata: b\n\n"),
            vec![ev("message", "a\nb")]
        );
    }

    #[test]
    fn comments_and_empty_events_are_skipped() {
        assert_eq!(parse_all(b": keep-alive\n\n\n\nevent: x\n\n"), vec![]);
    }

    #[test]
    fn value_without_space_and_unknown_fields() {
        assert_eq!(
            parse_all(b"event:e\nid: 7\nretry: 100\ndata:no-space\n\n"),
            vec![ev("e", "no-space")]
        );
    }

    #[test]
    fn incomplete_event_waits_for_the_blank_line() {
        let mut parser = SseParser::new();
        assert!(parser.feed(b"event: e\ndata: d\n").is_empty());
        assert_eq!(parser.feed(b"\n"), vec![ev("e", "d")]);
    }
}
