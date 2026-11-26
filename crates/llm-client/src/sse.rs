//! Adapted from nefor-sse; see LICENSE-nefor-MIT and README.

/// Find the next SSE frame boundary. The caller advances its slice rather
/// than shifting the buffer, and handles an unfinished frame at EOF.
pub(crate) fn find_frame_end(buf: &[u8]) -> Option<(usize, usize)> {
    for i in 0..buf.len().saturating_sub(1) {
        // Each SSE line ending may independently be CRLF, CR, or LF.
        let width = match buf[i] {
            b'\r' if buf[i + 1] == b'\n' => 2,
            b'\r' | b'\n' => 1,
            _ => continue,
        };
        let next = match buf.get(i + width..) {
            Some([b'\r', b'\n', ..]) => 2,
            Some([b'\r' | b'\n', ..]) => 1,
            _ => continue,
        };
        return Some((i, width + next));
    }
    None
}

pub(crate) fn parse_frame(frame: &str) -> Option<String> {
    let mut data = Vec::new();
    for line in frame.split(['\r', '\n']) {
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        if field == "data" {
            data.push(value);
        }
    }
    (!data.is_empty()).then(|| data.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_delimiters_and_multiline_data() {
        for delimiter in ["\n\n", "\r\r", "\r\n\r\n", "\n\r\n", "\r\n\n"] {
            let data = ": heartbeat\rdata: hello\r\ndata: world";
            let message = format!("{data}{delimiter}data: next");
            let (end, width) = find_frame_end(message.as_bytes()).unwrap();
            assert_eq!(end, data.len());
            assert_eq!(width, delimiter.len());
            assert_eq!(
                parse_frame(&message[..end]).as_deref(),
                Some("hello\nworld")
            );
            assert_eq!(find_frame_end(&message.as_bytes()[end + width..]), None);
        }
        // One CRLF line ending must not be confused with a blank line.
        assert_eq!(find_frame_end(b"data: hello\r\ndata: world\r\n"), None);
    }
}
