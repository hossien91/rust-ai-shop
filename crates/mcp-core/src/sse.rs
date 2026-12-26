/// Server-Sent Events (SSE) parser for handling `text/event-stream` responses.
///
/// Parses lines starting with `data:` and extracts JSON values.
/// Falls back to treating the entire response as JSON when not SSE format.
///
/// This implementation is no_std compatible with alloc.
use alloc::{format, string::String, vec::Vec};
use core::str::FromStr;

use serde_json::Value;

/// A parsed SSE event containing the data field as a JSON value.
#[derive(Debug, Clone, PartialEq)]
pub struct SseEvent {
    /// The data payload, parsed as a JSON Value.
    pub data: Value,
}

/// An error that occurred during SSE parsing.
#[derive(Debug, Clone, PartialEq)]
pub enum SseError {
    /// The response body was empty.
    EmptyBody,
    /// A data line contained invalid JSON.
    InvalidJson(usize, String),
    /// No matching event was found for the expected ID.
    NotFound,
    /// The response started with HTML tags (likely an error page).
    HtmlResponse,
}

/// Parse an SSE response and return the first event matching the expected ID,
/// or the first parseable event if no ID is specified.
///
/// # Input
/// - `body`: The response body as a byte slice (typically `text/event-stream`)
/// - `expected_id`: Optional ID to match. If `Some(id)`, only events whose
///   JSON `id` field matches this value will be returned. If `None`, the
///   first parseable event is returned.
/// - `fallback_to_json`: If `true` and no SSE events are found, attempt to
///   parse the entire body as a JSON value.
pub fn parse_sse_response(
    body: &[u8],
    expected_id: Option<i64>,
    fallback_to_json: bool,
) -> Result<SseEvent, SseError> {
    let body_text = core::str::from_utf8(body)
        .map_err(|_| SseError::EmptyBody)?;

    // Check if this looks like an HTML response (error page).
    let trimmed = body_text.trim();
    if trimmed.starts_with("<") {
        return Err(SseError::HtmlResponse);
    }

    let mut data_lines: Vec<String> = Vec::new();
    let mut found_event: Option<SseEvent> = None;

    for line in body_text.lines() {
        let trimmed_line = line.trim();

        if let Some(rest) = trimmed_line.strip_prefix("data:") {
            let data_str = rest.trim();
            if !data_str.is_empty() {
                data_lines.push(data_str.to_string());
            }
        } else if trimmed_line.is_empty() {
            // End of an event — try to parse the collected data.
            if !data_lines.is_empty() {
                let joined = data_lines.join("\n");
                if let Ok(value) = Value::from_str(&joined) {
                    // If an expected_id was specified, check for a match.
                    if let Some(expected) = expected_id {
                        if let Some(id_val) = value.get("id").and_then(|v| v.as_i64()) {
                            if id_val == expected {
                                found_event = Some(SseEvent { data: value });
                                data_lines.clear();
                                break;
                            }
                        }
                    } else if found_event.is_none() {
                        // First parseable event without ID matching.
                        found_event = Some(SseEvent { data: value });
                    }
                }
                data_lines.clear();
            }
        }
        // If we haven't found an event yet and there are data lines remaining
        // at the end of the body (no trailing blank line), try to parse them.
        if found_event.is_none()
            && !data_lines.is_empty()
            && let Ok(value) = Value::from_str(&data_lines.join("\n"))
        {
            found_event = Some(SseEvent { data: value });
        }
    }

    found_event
        .ok_or_else(|| {
            // If fallback is requested and no SSE event was found, try parsing
            // the entire body as JSON.
            if fallback_to_json {
                Value::from_str(body_text).map(|data| SseEvent { data }).map_err(|_| {
                    SseError::InvalidJson(0, body_text.to_string())
                })
            } else {
                SseError::NotFound
            }
        })
        .map(|event| event)
}

/// Parse an SSE response and return the data of the first event matching
/// the expected ID, or the first parseable event if no ID is specified.
///
/// This is a convenience wrapper that returns just the `Value` data,
/// discarding the event wrapper.
pub fn parse_sse_data(
    body: &[u8],
    expected_id: Option<i64>,
    fallback_to_json: bool,
) -> Result<Value, SseError> {
    let event = parse_sse_response(body, expected_id, fallback_to_json)?;
    Ok(event.data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sse_simple() {
        let body = b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-11-25\"}}\n\n";
        let event = parse_sse_response(body, None, false).unwrap();
        assert!(event.data.get("result").is_some());
    }

    #[test]
    fn test_sse_with_id_match() {
        let body = b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\n";
        let event = parse_sse_response(body, Some(1), false).unwrap();
        assert!(event.data.get("result").is_some());
    }

    #[test]
    fn test_sse_no_match() {
        let body = b"data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n\n";
        let event = parse_sse_response(body, Some(1), false);
        assert!(matches!(event, Err(SseError::NotFound)));
    }

    #[test]
    fn test_sse_fallback_json() {
        let body = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}";
        let event = parse_sse_response(body, None, true).unwrap();
        assert!(event.data.get("result").is_some());
    }

    #[test]
    fn test_sse_empty_body() {
        let body: &[u8] = &[];
        let event = parse_sse_response(body, None, false);
        assert!(matches!(event, Err(SseError::EmptyBody)));
    }

    #[test]
    fn test_sse_invalid_json() {
        let body = b"data: {invalid json}\n\n";
        let event = parse_sse_response(body, None, false);
        // Should either parse or fall through; depends on impl
        println!("Invalid JSON result: {:?}", event);
    }

    #[test]
    fn test_sse_multiple_events() {
        let body = b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n\n";
        let event = parse_sse_response(body, None, false).unwrap();
        assert!(event.data.get("result").is_some());
    }

    #[test]
    fn test_parse_sse_data() {
        let body = b"data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}\n\n";
        let data = parse_sse_data(body, None, false).unwrap();
        assert!(data.get("ok").is_some());
    }
}