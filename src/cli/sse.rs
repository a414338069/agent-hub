use serde_json::Value;

use super::client::ClientError;

#[derive(Debug, Clone)]
pub struct SseEvent {
    pub id: Option<i64>,
    pub data: Value,
}

#[derive(Default)]
pub struct SseParser {
    buffer: Vec<u8>,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, ClientError> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some((end, delimiter_len)) = find_delimiter(&self.buffer) {
            let block: Vec<u8> = self.buffer.drain(..end + delimiter_len).collect();
            if let Some(event) = parse_block(&block[..end])? {
                events.push(event);
            }
        }
        Ok(events)
    }
}

fn find_delimiter(buffer: &[u8]) -> Option<(usize, usize)> {
    for index in 0..buffer.len() {
        if buffer[index] == b'\n' && buffer.get(index + 1) == Some(&b'\n') {
            return Some((index, 2));
        }
        if buffer[index] == b'\r' {
            if buffer.get(index + 1) == Some(&b'\n')
                && buffer.get(index + 2) == Some(&b'\r')
                && buffer.get(index + 3) == Some(&b'\n')
            {
                return Some((index, 4));
            }
            if buffer.get(index + 1) == Some(&b'\r') {
                return Some((index, 2));
            }
        }
    }
    None
}

fn parse_block(block: &[u8]) -> Result<Option<SseEvent>, ClientError> {
    let text = std::str::from_utf8(block)
        .map_err(|error| ClientError::Decode(format!("SSE frame is not UTF-8: {error}")))?;
    let mut id = None;
    let mut data_lines: Vec<&str> = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "id" => {
                if !value.is_empty() {
                    id = Some(value.parse::<i64>().map_err(|_| {
                        ClientError::Decode(format!("invalid SSE event id: {value:?}"))
                    })?);
                }
            }
            "data" => data_lines.push(value),
            _ => {}
        }
    }
    if data_lines.is_empty() {
        return Ok(None);
    }
    let data = serde_json::from_str(&data_lines.join("\n"))
        .map_err(|error| ClientError::Decode(format!("invalid SSE JSON data: {error}")))?;
    Ok(Some(SseEvent { id, data }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chunked_crlf_frames_and_ignores_comments() {
        let mut parser = SseParser::new();
        assert!(parser.push(b": keep-alive\r\n\r").unwrap().is_empty());
        let first = parser
            .push(b"\nid: 12\r\ndata: {\"id\":12,\r\ndata: \"event_type\":\"gate_passed\"}\r\n\r\n")
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].id, Some(12));
        assert_eq!(first[0].data["event_type"], "gate_passed");
        let second = parser
            .push(b"id: 13\ndata: {\"id\":13,\"event_type\":\"review_approved\"}\n\n")
            .unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].id, Some(13));
    }
}
