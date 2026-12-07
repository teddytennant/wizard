//! Server-sent events framing, shared by every streaming provider.

/// Take the next `data:` payload out of `buf`, trimmed. Comments, `event:`
/// lines and blank lines are consumed and skipped. `None` once no complete
/// line is left; a partial line stays buffered for the next read.
pub fn next_data(buf: &mut Vec<u8>) -> Option<String> {
    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let line: Vec<u8> = buf.drain(..=pos).collect();
        let line = String::from_utf8_lossy(&line);
        if let Some(payload) = line.trim().strip_prefix("data:") {
            return Some(payload.trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yields_data_payloads_and_keeps_a_partial_line() {
        let mut buf =
            b": keep-alive\nevent: delta\ndata: {\"a\":1}\r\n\ndata:[DONE]\ndata: {\"b\"".to_vec();
        assert_eq!(next_data(&mut buf).as_deref(), Some("{\"a\":1}"));
        assert_eq!(next_data(&mut buf).as_deref(), Some("[DONE]"));
        assert_eq!(next_data(&mut buf), None);
        assert_eq!(buf, b"data: {\"b\"");
    }
}
