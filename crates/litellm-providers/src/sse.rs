use bytes::Bytes;
use futures::Stream;
use std::pin::Pin;
use std::task::{Context, Poll};

/// Minimal SSE parser: converts a byte stream into `data:` payload lines.
pub struct SseStream<S> {
    inner: S,
    buffer: Vec<u8>,
}

impl<S> SseStream<S> {
    pub fn new(inner: S) -> Self {
        Self { inner, buffer: Vec::new() }
    }
}

impl<S: Stream<Item = reqwest::Result<Bytes>> + Unpin> Stream for SseStream<S> {
    type Item = crate::Result<String>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            // Do we have a complete event (terminated by a blank line)?
            if let Some((end, consumed)) = find_event_end(&self.buffer) {
                let event: Vec<u8> = self.buffer.drain(..end).collect();
                self.buffer.drain(..consumed - end);
                if let Some(data) = extract_data(&event) {
                    return Poll::Ready(Some(Ok(data)));
                }
                continue;
            }
            match Pin::new(&mut self.inner).poll_next(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => {
                    if self.buffer.is_empty() {
                        return Poll::Ready(None);
                    }
                    let rest = std::mem::take(&mut self.buffer);
                    if let Some(data) = extract_data(&rest) {
                        return Poll::Ready(Some(Ok(data)));
                    }
                    return Poll::Ready(None);
                }
                Poll::Ready(Some(Err(e))) => return Poll::Ready(Some(Err(e.into()))),
                Poll::Ready(Some(Ok(chunk))) => {
                    self.buffer.extend_from_slice(&chunk);
                }
            }
        }
    }
}

/// Per the SSE spec a line can end with "\r\n", "\n" or "\r". An event is
/// a sequence of non-empty lines followed by an empty line. Returns
/// (event_end, total_bytes_to_consume) where event_end is the byte offset
/// of the event body and consumed covers the event plus its blank line.
fn find_event_end(buf: &[u8]) -> Option<(usize, usize)> {
    let mut line_start = 0usize;
    let mut i = 0usize;
    while i < buf.len() {
        match buf[i] {
            b'\n' => {
                if line_start == i {
                    // empty line -> event complete
                    return Some((line_start, i + 1));
                }
                line_start = i + 1;
                i = line_start;
            }
            b'\r' => {
                let crlf = i + 1 < buf.len() && buf[i + 1] == b'\n';
                let term_len = if crlf { 2 } else { 1 };
                if i + 1 >= buf.len() {
                    // trailing lone \r: could be the first half of a split \r\n
                    return None;
                }
                if line_start == i {
                    return Some((line_start, i + term_len));
                }
                line_start = i + term_len;
                i = line_start;
            }
            _ => i += 1,
        }
    }
    None
}

/// SSE spec: an event's payload is all `data:` lines joined with "\n".
/// Lines that are not `data:` (comments, `event:`, ids) are ignored.
fn extract_data(event: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(event);
    let mut datas: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(data) = line.strip_prefix("data:") {
            datas.push(data.strip_prefix(' ').unwrap_or(data).to_string());
        }
    }
    if datas.is_empty() {
        None
    } else {
        Some(datas.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use futures::StreamExt;

    type S = SseStream<futures::stream::Iter<std::vec::IntoIter<reqwest::Result<Bytes>>>>;

    fn stream_of(chunks: Vec<&str>) -> S {
        SseStream::new(futures::stream::iter(
            chunks
                .into_iter()
                .map(|c| Ok(Bytes::from(c.to_string())))
                .collect::<Vec<_>>(),
        ))
    }

    #[tokio::test]
    async fn parses_simple_events() {
        let mut s = stream_of(vec!["data: hello\n\ndata: world\n\n"]);
        assert_eq!(s.next().await.map(|r| r.ok()), Some(Some("hello".to_string())));
        assert_eq!(s.next().await.map(|r| r.ok()), Some(Some("world".to_string())));
        assert_eq!(s.next().await.map(|r| r.ok()), None);
    }

    #[tokio::test]
    async fn parses_events_split_across_chunks() {
        let mut s = stream_of(vec!["data: par", "tial\n\ndata: se", "cond\n\n"]);
        // first event completes only when the second chunk arrives
        assert_eq!(s.next().await.map(|r| r.ok()), Some(Some("partial".to_string())));
        assert_eq!(s.next().await.map(|r| r.ok()), Some(Some("second".to_string())));
        assert_eq!(s.next().await.map(|r| r.ok()), None);
    }

    #[tokio::test]
    async fn joins_multiple_data_lines_per_sse_spec() {
        let mut s = stream_of(vec!["data: a\ndata: b\n\n"]);
        assert_eq!(s.next().await.map(|r| r.ok()), Some(Some("a\nb".to_string())));
        assert_eq!(s.next().await.map(|r| r.ok()), None);
    }

    #[tokio::test]
    async fn data_without_space_after_colon() {
        let mut s = stream_of(vec!["data:nospace\n\n"]);
        assert_eq!(s.next().await.map(|r| r.ok()), Some(Some("nospace".to_string())));
    }

    #[tokio::test]
    async fn handles_done_marker_and_multiline() {
        let mut s = stream_of(vec!["data: [DONE]\n\n"]);
        assert_eq!(s.next().await.map(|r| r.ok()), Some(Some("[DONE]".to_string())));
        assert_eq!(s.next().await.map(|r| r.ok()), None);
    }

    #[tokio::test]
    async fn flushes_trailing_without_blank_line() {
        let mut s = stream_of(vec!["data: tail"]);
        assert_eq!(s.next().await.map(|r| r.ok()), Some(Some("tail".to_string())));
        assert_eq!(s.next().await.map(|r| r.ok()), None);
    }

    #[tokio::test]
    async fn ignores_comment_lines() {
        let mut s = stream_of(vec![":event: keepalive\n\ndata: real\n\n"]);
        assert_eq!(s.next().await.map(|r| r.ok()), Some(Some("real".to_string())));
        assert_eq!(s.next().await.map(|r| r.ok()), None);
    }
}

#[cfg(test)]
mod crlf_and_edge_tests {
    use super::*;
    use bytes::Bytes;
    use futures::StreamExt;

    type S = SseStream<futures::stream::Iter<std::vec::IntoIter<reqwest::Result<Bytes>>>>;

    fn stream_of(chunks: Vec<&str>) -> S {
        SseStream::new(futures::stream::iter(
            chunks
                .into_iter()
                .map(|c| Ok(Bytes::from(c.to_string())))
                .collect::<Vec<_>>(),
        ))
    }

    async fn collect(mut s: S) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(item) = s.next().await {
            out.push(item.unwrap());
        }
        out
    }

    #[tokio::test]
    async fn crlf_framing_per_sse_spec() {
        // Real-world servers (per the SSE spec) use CRLF line endings.
        let s = stream_of(vec!["data: a\r\n\r\ndata: b\r\n\r\n"]);
        let got = collect(s).await;
        assert_eq!(got, vec!["a".to_string(), "b".to_string()]);
    }

    #[tokio::test]
    async fn mixed_line_endings() {
        let s = stream_of(vec!["data: x\n\r\ndata: y\r\n\n"]);
        let got = collect(s).await;
        assert_eq!(got.len(), 2, "got: {got:?}");
        assert_eq!(got[0], "x");
        assert_eq!(got[1], "y");
    }

    #[tokio::test]
    async fn crlf_data_trailing_carriage_return_stripped() {
        let s = stream_of(vec!["data: {\"a\":1}\r\n\r\n"]);
        let got = collect(s).await;
        assert_eq!(got, vec!["{\"a\":1}".to_string()], "carriage return must not corrupt payloads: {got:?}");
    }

    #[tokio::test]
    async fn many_blank_lines_between_events() {
        let s = stream_of(vec!["data: a\n\n\n\ndata: b\n\n"]);
        let got = collect(s).await;
        assert_eq!(got, vec!["a".to_string(), "b".to_string()]);
    }

    #[tokio::test]
    async fn empty_stream_and_empty_events() {
        let s = stream_of(vec![]);
        assert!(collect(s).await.is_empty());
        let s = stream_of(vec!["\n\n\n\n"]);
        assert!(collect(s).await.is_empty(), "empty events emit nothing");
        let s = stream_of(vec![":comment\n\n"]);
        assert!(collect(s).await.is_empty());
    }

    #[tokio::test]
    async fn chunked_byte_by_byte() {
        let raw = "data: h\ndata: i\n\ndata: done\n\n";
        let chunks: Vec<String> = raw.chars().map(|c| c.to_string()).collect();
        let refs: Vec<&str> = chunks.iter().map(|s| s.as_str()).collect();
        let s = stream_of(refs);
        let got = collect(s).await;
        assert_eq!(got, vec!["h\ni".to_string(), "done".to_string()]);
    }

    #[tokio::test]
    async fn data_colon_inside_payload_preserved() {
        let s = stream_of(vec!["data: {\"json\": \"with: colons\"}\n\n"]);
        let got = collect(s).await;
        assert_eq!(got, vec!["{\"json\": \"with: colons\"}".to_string()]);
    }
}
