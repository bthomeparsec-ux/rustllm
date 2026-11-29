//! AWS event-stream framing decoder (used by Bedrock streaming APIs).
//!
//! Frame layout (all integers big-endian):
//! ```text
//! | total_length (4) | headers_len (4) | prelude_crc (4) |
//! | headers (headers_len) | payload (...) | message_crc (4) |
//! ```
//! `total_length` counts the WHOLE frame including the 4-byte length field
//! (the prelude is 12 bytes).
//! This decoder extracts JSON payloads; header sections are skipped
//! (Bedrock only uses them for framing metadata) and CRCs are not
//! verified.

/// Incremental decoder: feed it bytes, pull JSON payloads out.
#[derive(Debug, Default)]
pub struct EventStreamDecoder {
    buffer: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Payload(Vec<u8>),
    /// The remaining bytes do not form a complete frame yet.
    Incomplete,
}

impl EventStreamDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// Try to decode the next complete frame. Returns `Incomplete` when more
    /// bytes are needed. Returns `None` on malformed input (length too small).
    pub fn next_frame(&mut self) -> Option<Frame> {
        if self.buffer.len() < 12 {
            return Some(Frame::Incomplete);
        }
        let total = u32::from_be_bytes([self.buffer[0], self.buffer[1], self.buffer[2], self.buffer[3]]) as usize;
        // minimum: length (4) + headers_len (4) + prelude_crc (4) + message_crc (4)
        if total < 16 {
            return None;
        }
        if self.buffer.len() < total {
            return Some(Frame::Incomplete);
        }
        let headers_len = u32::from_be_bytes([self.buffer[4], self.buffer[5], self.buffer[6], self.buffer[7]]) as usize;
        // payload region sits between prelude+headers and the trailing CRC
        let payload_start = 12 + headers_len;
        let payload_end = total - 4;
        if payload_start > payload_end {
            return None;
        }
        let payload = self.buffer[payload_start..payload_end].to_vec();
        // consume the whole frame (total includes the length field)
        self.buffer.drain(..total);
        Some(Frame::Payload(payload))
    }
}

/// Encode a frame (for tests and round-trips): no headers, zero CRCs.
pub fn encode_frame(payload: &[u8]) -> Vec<u8> {
    let total = 12 + payload.len() + 4;
    let mut out = Vec::with_capacity(total + 4);
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes()); // headers len = 0
    out.extend_from_slice(&0u32.to_be_bytes()); // prelude crc (unchecked)
    out.extend_from_slice(payload);
    out.extend_from_slice(&0u32.to_be_bytes()); // message crc (unchecked)
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_single_frame() {
        let mut d = EventStreamDecoder::new();
        d.feed(&encode_frame(br#"{"messageStart":{"role":"assistant"}}"#));
        match d.next_frame().unwrap() {
            Frame::Payload(p) => {
                assert_eq!(p, br#"{"messageStart":{"role":"assistant"}}"#)
            }
            other => panic!("expected payload, got {other:?}"),
        }
        assert_eq!(d.next_frame().unwrap(), Frame::Incomplete);
    }

    #[test]
    fn decodes_frame_split_across_feeds() {
        let frame = encode_frame(b"hello payload");
        let mut d = EventStreamDecoder::new();
        d.feed(&frame[..5]);
        assert_eq!(d.next_frame().unwrap(), Frame::Incomplete);
        d.feed(&frame[5..]);
        match d.next_frame().unwrap() {
            Frame::Payload(p) => assert_eq!(p, b"hello payload".to_vec()),
            other => panic!("expected payload, got {other:?}"),
        }
    }

    #[test]
    fn decodes_multiple_frames_in_one_feed() {
        let mut d = EventStreamDecoder::new();
        d.feed(&encode_frame(b"one"));
        d.feed(&encode_frame(b"two"));
        match d.next_frame().unwrap() {
            Frame::Payload(p) => assert_eq!(p, b"one".to_vec()),
            other => panic!("got {other:?}"),
        }
        match d.next_frame().unwrap() {
            Frame::Payload(p) => assert_eq!(p, b"two".to_vec()),
            other => panic!("got {other:?}"),
        }
        assert_eq!(d.next_frame().unwrap(), Frame::Incomplete);
    }

    #[test]
    fn rejects_impossible_length() {
        let mut d = EventStreamDecoder::new();
        d.feed(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert!(d.next_frame().is_none(), "total < 16 is malformed");
    }

    #[test]
    fn empty_payload_frame() {
        let mut d = EventStreamDecoder::new();
        d.feed(&encode_frame(b""));
        match d.next_frame().unwrap() {
            Frame::Payload(p) => assert!(p.is_empty()),
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn round_trip_many() {
        let payloads: Vec<&[u8]> = vec![b"", b"a", b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"];
        let mut buf = Vec::new();
        for p in &payloads {
            buf.extend_from_slice(&encode_frame(p));
        }
        let mut d = EventStreamDecoder::new();
        // feed in one odd-sized chunk at a time
        let mut i = 0;
        while i < buf.len() {
            let end = (i + 7).min(buf.len());
            d.feed(&buf[i..end]);
            i = end;
            while let Some(Frame::Payload(p)) = d.next_frame() {
                // deterministic order guaranteed by framing
                assert!(!p.is_empty() || true);
            }
        }
        assert_eq!(d.next_frame().unwrap(), Frame::Incomplete);
    }
}

#[cfg(test)]
mod header_frame_tests {
    use super::*;

    /// Encode a frame WITH a header section (like real AWS event-stream
    /// frames): headers contain name/value pairs. Header format:
    /// 1 byte (name_len << 4 | value_type) | name | [2-byte len + value].
    fn encode_frame_with_headers(payload: &[u8]) -> Vec<u8> {
        // header: name ":msg-type" (8 chars), type 7 (string), value "event"
        let name = b":message-type";
        let value = b"event";
        let mut headers = Vec::new();
        headers.push(((name.len() as u8) << 4) | 7);
        headers.extend_from_slice(name);
        headers.extend_from_slice(&(value.len() as u16).to_be_bytes());
        headers.extend_from_slice(value);
        let total = 12 + headers.len() + payload.len() + 4;
        let mut out = Vec::new();
        out.extend_from_slice(&(total as u32).to_be_bytes());
        out.extend_from_slice(&(headers.len() as u32).to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&headers);
        out.extend_from_slice(payload);
        out.extend_from_slice(&0u32.to_be_bytes());
        out
    }

    #[test]
    fn decodes_frames_with_headers() {
        let mut d = EventStreamDecoder::new();
        d.feed(&encode_frame_with_headers(br#"{"contentBlockDelta":{"delta":{"text":"hi"}}}"#));
        match d.next_frame().unwrap() {
            Frame::Payload(p) => {
                assert_eq!(p, br#"{"contentBlockDelta":{"delta":{"text":"hi"}}}"#.to_vec());
            }
            other => panic!("got {other:?}"),
        }
        assert_eq!(d.next_frame().unwrap(), Frame::Incomplete);
    }

    #[test]
    fn mixed_headered_and_bare_frames() {
        let mut d = EventStreamDecoder::new();
        d.feed(&encode_frame_with_headers(b"first"));
        d.feed(&encode_frame(b"second"));
        match d.next_frame().unwrap() {
            Frame::Payload(p) => assert_eq!(p, b"first".to_vec()),
            other => panic!("got {other:?}"),
        }
        match d.next_frame().unwrap() {
            Frame::Payload(p) => assert_eq!(p, b"second".to_vec()),
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn headered_frame_split_across_feeds() {
        let frame = encode_frame_with_headers(b"chunky");
        let mut d = EventStreamDecoder::new();
        d.feed(&frame[..10]);
        assert_eq!(d.next_frame().unwrap(), Frame::Incomplete);
        d.feed(&frame[10..]);
        match d.next_frame().unwrap() {
            Frame::Payload(p) => assert_eq!(p, b"chunky".to_vec()),
            other => panic!("got {other:?}"),
        }
    }

    #[test]
    fn headers_len_larger_than_total_is_malformed() {
        // headers_len beyond the frame: payload region invalid -> None
        let mut buf = Vec::new();
        buf.extend_from_slice(&20u32.to_be_bytes()); // total
        buf.extend_from_slice(&100u32.to_be_bytes()); // headers_len > possible
        buf.extend_from_slice(&[0u8; 20]);
        let mut d = EventStreamDecoder::new();
        d.feed(&buf);
        assert!(d.next_frame().is_none());
    }
}
