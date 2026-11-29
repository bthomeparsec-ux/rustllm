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
            if let Some(pos) = find_event_end(&self.buffer) {
                let event: Vec<u8> = self.buffer.drain(..pos).collect();
                let skip = 2.min(self.buffer.len());
                self.buffer.drain(..skip);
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

fn find_event_end(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\n\n")
}

/// SSE spec: an event's payload is all `data:` lines joined with "\n".
/// Lines that are not `data:` (comments, `event:`, ids) are ignored.
fn extract_data(event: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(event);
    let mut datas: Vec<String> = Vec::new();
    for line in text.lines() {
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

    fn stream_of(chunks: Vec<&str>) -> SseStream<futures::stream::Iter<std::vec::IntoIter<reqwest::Result<Bytes>>>> {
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
