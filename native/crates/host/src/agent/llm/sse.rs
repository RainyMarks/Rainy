//! Server-sent events: `event:` and `data:` lines, an empty line ending each event.

/// Hard ceiling on one buffered SSE line (16 MiB) and one accumulated event (32 MiB) to prevent OOM on malformed streams.
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_EVENT_BYTES: usize = 32 * 1024 * 1024;

/// Splits a byte stream into events; a line may arrive in pieces and a character across chunks.
#[derive(Default)]
pub struct Events {
    buffer: Vec<u8>,
    name: String,
    /// Each data field includes its trailing newline, even an empty field.
    data: String,
    discarding_line: bool,
    discarding_event: bool,
    /// A CR already ended a line. Absorb a following LF even if the pair straddles chunks.
    pending_lf: bool,
}

impl Events {
    /// The events a chunk completes, as `(event name, data)`.
    pub fn push(&mut self, mut chunk: &[u8]) -> Vec<(String, String)> {
        let mut events = Vec::new();
        while !chunk.is_empty() {
            if std::mem::take(&mut self.pending_lf) && chunk[0] == b'\n' {
                chunk = &chunk[1..];
                continue;
            }
            // Scan only new bytes. Complete lines borrow the chunk, and only split lines need a buffer.
            let end = chunk.iter().position(|byte| *byte == b'\n' || *byte == b'\r').unwrap_or(chunk.len());
            let (part, rest) = chunk.split_at(end);
            if self.discarding_line || self.buffer.len().saturating_add(part.len()) >= MAX_LINE_BYTES {
                self.buffer.clear();
                self.discarding_line = true;
                self.discarding_event = true;
                self.data = String::new();
            } else if rest.is_empty() {
                self.buffer.extend_from_slice(part);
            } else if self.buffer.is_empty() {
                self.line(&String::from_utf8_lossy(part), &mut events);
            } else {
                let mut buffer = std::mem::take(&mut self.buffer);
                buffer.extend_from_slice(part);
                self.line(&String::from_utf8_lossy(&buffer), &mut events);
                buffer.clear();
                self.buffer = buffer;
            }
            let Some((&delimiter, tail)) = rest.split_first() else { break };
            self.discarding_line = false;
            self.pending_lf = delimiter == b'\r';
            chunk = tail;
        }
        events
    }

    /// The last event of a stream that ended without an empty line.
    pub fn finish(&mut self) -> Vec<(String, String)> {
        let mut events = Vec::new();
        if !self.discarding_line && !self.buffer.is_empty() {
            let buffer = std::mem::take(&mut self.buffer);
            self.line(&String::from_utf8_lossy(&buffer), &mut events);
        }
        self.buffer.clear();
        self.discarding_line = false;
        self.pending_lf = false;
        self.line("", &mut events);
        events
    }

    fn line(&mut self, line: &str, events: &mut Vec<(String, String)>) {
        if line.is_empty() {
            if !self.discarding_event && !self.data.is_empty() {
                self.data.pop();
                events.push((std::mem::take(&mut self.name), std::mem::take(&mut self.data)));
            }
            self.name.clear();
            self.discarding_event = false;
            return;
        }
        if self.discarding_event || line.starts_with(':') {
            return;
        }
        let (field, value) = line.split_once(':').map_or((line, ""), |(field, value)| (field, value.strip_prefix(' ').unwrap_or(value)));
        match field {
            "event" => self.name = value.to_owned(),
            "data" => {
                if self.data.len().saturating_add(value.len() + 1) > MAX_EVENT_BYTES {
                    self.discarding_event = true;
                    self.data = String::new();
                    return;
                }
                self.data.reserve(value.len() + 1);
                self.data.push_str(value);
                self.data.push('\n');
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_events_across_chunks() {
        let mut events = Events::default();
        assert!(events.push(b"event: a\r\ndata: {\"x\"").is_empty());
        assert_eq!(events.push(b":1}\r\n\r\ndata: [DONE]\n\n"), vec![("a".to_owned(), "{\"x\":1}".to_owned()), (String::new(), "[DONE]".to_owned())]);
        assert!(events.push("data: 雨".as_bytes()).is_empty());
        assert_eq!(events.finish(), vec![(String::new(), "雨".to_owned())]);
    }

    #[test]
    fn every_pair_of_chunk_boundaries_preserves_fields_utf8_and_eof() {
        let wire = ": ping\r\nevent: delta\rdata: 雨🌧️\ndata:\r\ndata:  tail\r\n\r\ndata\n\ndata: 末".as_bytes();
        let expected = vec![("delta".to_owned(), "雨🌧️\n\n tail".to_owned()), (String::new(), String::new()), (String::new(), "末".to_owned())];
        for first in 0..=wire.len() {
            for second in first..=wire.len() {
                let mut events = Events::default();
                let mut parsed = events.push(&wire[..first]);
                parsed.extend(events.push(&wire[first..second]));
                parsed.extend(events.push(&wire[second..]));
                parsed.extend(events.finish());
                assert_eq!(parsed, expected, "split at {first} and {second}");
                assert!(events.finish().is_empty());
            }
        }
    }

    #[test]
    fn empty_data_fields_count_towards_event_limit_and_recover_at_blank_line() {
        let mut events = Events { data: "\n".repeat(MAX_EVENT_BYTES), ..Events::default() };
        assert_eq!(events.push(b"data:\ndata: ignored\n\ndata: ok\n\n"), vec![(String::new(), "ok".to_owned())]);
    }

    #[test]
    fn discarding_oversized_line_absorbs_crlf_split_across_chunks() {
        let mut events = Events::default();
        let mut oversized = b"data: ".to_vec();
        oversized.resize(MAX_LINE_BYTES + 16, b'x');
        oversized.push(b'\r');
        // `\r` ends chunk 1; `\n` starts chunk 2 and must NOT end the discarded event prematurely.
        assert!(events.push(&oversized).is_empty());
        assert!(events.push(b"\ndata: still-part-of-oversized-event\r\n\r\n").is_empty());
        assert_eq!(events.push(b"data: next-ok\r\n\r\n"), vec![(String::new(), "next-ok".to_owned())]);
    }

    #[test]
    fn max_line_boundary_does_not_split_crlf_into_blank_line() {
        let mut events = Events::default();
        // The longest valid line ends with CR as the last byte of the first chunk.
        let mut payload = b"data: ".to_vec();
        payload.resize(MAX_LINE_BYTES - 1, b'a');
        payload.extend_from_slice(b"\r\ndata: tail\r\n\r\n");
        assert!(events.push(&payload[..MAX_LINE_BYTES]).is_empty());
        let parsed = events.push(&payload[MAX_LINE_BYTES..]);
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].1.ends_with("\ntail"));
        assert_eq!(parsed[0].1.len(), (MAX_LINE_BYTES - 1 - 6) + 1 + 4);
    }
}
