//! Wire framing.
//!
//! A frame is `kind: u8`, `len: u32` little-endian, then `len` payload bytes.
//!
//! | kind | payload |
//! |---|---|
//! | 1 message | UTF-8 JSON |
//! | 2 buffer begin | id `u64`, total length `u64` |
//! | 3 buffer chunk | id `u64`, data |
//! | 4 buffer abort | id `u64` |
//!
//! A buffer is complete when its chunks add up to the length its begin frame declared. Every
//! size is checked against [`Limits`] from the header alone, before the payload is waited for,
//! so a hostile length cannot make the reader allocate or block on it. The first error poisons
//! the [`Decoder`]: after a framing error the stream position is meaningless.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Version of this framing; exchanged in `core.hello`.
pub const FRAMING_VERSION: u32 = 1;

pub const HEADER_LEN: usize = 5;
const ID_LEN: usize = 8;

pub const KIND_MESSAGE: u8 = 1;
pub const KIND_BUFFER_BEGIN: u8 = 2;
pub const KIND_BUFFER_CHUNK: u8 = 3;
pub const KIND_BUFFER_ABORT: u8 = 4;

/// What a receiver accepts. Both sides announce theirs in `core.hello`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// Largest JSON message payload, in bytes.
    pub max_message: u32,
    /// Largest data part of one buffer chunk frame, in bytes.
    pub max_chunk: u32,
    /// Largest single buffer, in bytes.
    pub max_buffer: u64,
    /// Buffers begun and not yet complete, at once.
    pub max_outstanding_buffers: u32,
    /// Sum of the declared lengths of those buffers.
    pub max_outstanding_bytes: u64,
}

impl Limits {
    /// What a peer that has not authenticated yet may send: one small message, no buffers.
    pub const fn handshake() -> Self {
        Self { max_message: 64 << 10, max_chunk: 0, max_buffer: 0, max_outstanding_buffers: 0, max_outstanding_bytes: 0 }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_message: 16 << 20, max_chunk: 1 << 20, max_buffer: 1 << 30, max_outstanding_buffers: 16, max_outstanding_bytes: 2 << 30 }
    }
}

/// A complete unit delivered by the [`Decoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Message(Vec<u8>),
    Buffer { id: u64, data: Vec<u8> },
    BufferAborted { id: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FrameError {
    #[error("unknown frame kind {0}")]
    UnknownKind(u8),
    #[error("message of {len} bytes is over the {max}-byte limit")]
    MessageTooLarge { len: u32, max: u32 },
    #[error("buffer chunk of {len} bytes is over the {max}-byte limit")]
    ChunkTooLarge { len: u32, max: u32 },
    #[error("frame kind {kind} has a {len}-byte payload, which that kind cannot have")]
    BadLength { kind: u8, len: u32 },
    #[error("buffer {id} declares {len} bytes, over the {max}-byte limit")]
    BufferTooLarge { id: u64, len: u64, max: u64 },
    #[error("more than {max} buffers outstanding")]
    TooManyBuffers { max: u32 },
    #[error("outstanding buffers would exceed {max} bytes")]
    OutstandingBytes { max: u64 },
    #[error("buffer {0} begun twice")]
    DuplicateBuffer(u64),
    #[error("buffer {0} was never begun")]
    UnknownBuffer(u64),
    #[error("buffer {id} received more than its declared {len} bytes")]
    BufferOverrun { id: u64, len: u64 },
    #[error("stream ended inside a frame ({pending} bytes of it read)")]
    Truncated { pending: usize },
    #[error("stream ended with {count} buffers incomplete")]
    IncompleteBuffers { count: usize },
}

/// Bytes as a short readable string: printable ASCII as is, everything else as `\xNN`.
pub fn as_text(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes {
        match b {
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out
}

pub fn encode_message(json: &[u8], out: &mut Vec<u8>) {
    header(KIND_MESSAGE, json.len(), out);
    out.extend_from_slice(json);
}

pub fn encode_buffer_begin(id: u64, len: u64, out: &mut Vec<u8>) {
    header(KIND_BUFFER_BEGIN, 2 * ID_LEN, out);
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
}

pub fn encode_buffer_chunk(id: u64, data: &[u8], out: &mut Vec<u8>) {
    header(KIND_BUFFER_CHUNK, ID_LEN + data.len(), out);
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(data);
}

pub fn encode_buffer_abort(id: u64, out: &mut Vec<u8>) {
    header(KIND_BUFFER_ABORT, ID_LEN, out);
    out.extend_from_slice(&id.to_le_bytes());
}

// Callers bound every payload by `Limits`, all far below 4 GiB.
fn header(kind: u8, len: usize, out: &mut Vec<u8>) {
    let len = u32::try_from(len).unwrap_or(u32::MAX);
    out.push(kind);
    out.extend_from_slice(&len.to_le_bytes());
}

struct Incoming {
    len: u64,
    data: Vec<u8>,
}

/// Incremental, sans-IO frame decoder: feed bytes with [`Decoder::push`], take events with
/// [`Decoder::next_event`], call [`Decoder::finish`] at end of stream.
pub struct Decoder {
    limits: Limits,
    pending: Vec<u8>,
    start: usize,
    buffers: HashMap<u64, Incoming>,
    outstanding_bytes: u64,
    failed: Option<FrameError>,
    failed_at: Vec<u8>,
}

/// How many bytes at a framing error are kept for the error message.
pub const CONTEXT_LEN: usize = 80;

impl Decoder {
    pub fn new(limits: Limits) -> Self {
        Self { limits, pending: Vec::new(), start: 0, buffers: HashMap::new(), outstanding_bytes: 0, failed: None, failed_at: Vec::new() }
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// Replaces the limits for frames not yet decoded (the handshake limits give way to the
    /// negotiated ones once the peer has proved itself). Buffers already begun keep counting.
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    pub fn push(&mut self, bytes: &[u8]) {
        if self.failed.is_some() {
            return;
        }
        if self.start > 0 && self.start * 2 >= self.pending.len() {
            self.pending.drain(..self.start);
            self.start = 0;
        }
        self.pending.extend_from_slice(bytes);
    }

    /// Bytes received and not yet consumed by a complete frame.
    pub fn buffered(&self) -> usize {
        self.pending.len() - self.start
    }

    pub fn next_event(&mut self) -> Result<Option<Event>, FrameError> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        let result = self.decode();
        if let Err(e) = &result {
            self.failed = Some(e.clone());
            self.failed_at = self.pending.get(self.start..).unwrap_or_default().iter().take(CONTEXT_LEN).copied().collect();
            self.pending = Vec::new();
            self.start = 0;
            self.buffers.clear();
        }
        result
    }

    /// After a framing error: up to 80 bytes of the stream from the frame that failed, for the
    /// error message (a library printing text to the channel shows up here as text).
    pub fn failed_at(&self) -> &[u8] {
        &self.failed_at
    }

    /// The stream has ended: an error if it ended inside a frame or with buffers incomplete.
    pub fn finish(&self) -> Result<(), FrameError> {
        if let Some(e) = &self.failed {
            return Err(e.clone());
        }
        match self.buffered() {
            0 if self.buffers.is_empty() => Ok(()),
            0 => Err(FrameError::IncompleteBuffers { count: self.buffers.len() }),
            pending => Err(FrameError::Truncated { pending }),
        }
    }

    fn decode(&mut self) -> Result<Option<Event>, FrameError> {
        loop {
            let available = self.pending.get(self.start..).unwrap_or_default();
            let Some((&kind, rest)) = available.split_first() else { return Ok(None) };
            let Some(len_bytes) = rest.first_chunk::<4>() else { return Ok(None) };
            let len = u32::from_le_bytes(*len_bytes);
            self.check_header(kind, len)?;
            let Some(payload) = rest.get(4..4 + len as usize) else { return Ok(None) };
            let payload = payload.to_vec();
            self.start += HEADER_LEN + len as usize;
            if let Some(event) = self.apply(kind, payload)? {
                return Ok(Some(event));
            }
        }
    }

    fn check_header(&self, kind: u8, len: u32) -> Result<(), FrameError> {
        let max = self.limits.max_message;
        let ok = match kind {
            KIND_MESSAGE if len > max => return Err(FrameError::MessageTooLarge { len, max }),
            KIND_MESSAGE => true,
            KIND_BUFFER_BEGIN => len as usize == 2 * ID_LEN,
            KIND_BUFFER_CHUNK => {
                let data = len.checked_sub(ID_LEN as u32).ok_or(FrameError::BadLength { kind, len })?;
                if data > self.limits.max_chunk {
                    return Err(FrameError::ChunkTooLarge { len: data, max: self.limits.max_chunk });
                }
                true
            }
            KIND_BUFFER_ABORT => len as usize == ID_LEN,
            other => return Err(FrameError::UnknownKind(other)),
        };
        if ok { Ok(()) } else { Err(FrameError::BadLength { kind, len }) }
    }

    fn apply(&mut self, kind: u8, payload: Vec<u8>) -> Result<Option<Event>, FrameError> {
        let id = || payload.first_chunk::<8>().map(|b| u64::from_le_bytes(*b)).ok_or(FrameError::BadLength { kind, len: 0 });
        match kind {
            KIND_MESSAGE => Ok(Some(Event::Message(payload))),
            KIND_BUFFER_BEGIN => {
                let id = id()?;
                let len = payload.get(ID_LEN..).and_then(|b| b.first_chunk::<8>()).map(|b| u64::from_le_bytes(*b)).unwrap_or(0);
                self.begin(id, len)
            }
            KIND_BUFFER_CHUNK => {
                let id = id()?;
                self.chunk(id, payload.get(ID_LEN..).unwrap_or_default())
            }
            _ => {
                let id = id()?;
                let incoming = self.buffers.remove(&id).ok_or(FrameError::UnknownBuffer(id))?;
                self.outstanding_bytes -= incoming.len;
                Ok(Some(Event::BufferAborted { id }))
            }
        }
    }

    fn begin(&mut self, id: u64, len: u64) -> Result<Option<Event>, FrameError> {
        let limits = self.limits;
        if len > limits.max_buffer {
            return Err(FrameError::BufferTooLarge { id, len, max: limits.max_buffer });
        }
        if self.buffers.contains_key(&id) {
            return Err(FrameError::DuplicateBuffer(id));
        }
        if limits.max_outstanding_buffers == 0 {
            return Err(FrameError::TooManyBuffers { max: 0 });
        }
        if len == 0 {
            return Ok(Some(Event::Buffer { id, data: Vec::new() }));
        }
        if self.buffers.len() >= limits.max_outstanding_buffers as usize {
            return Err(FrameError::TooManyBuffers { max: limits.max_outstanding_buffers });
        }
        if self.outstanding_bytes + len > limits.max_outstanding_bytes {
            return Err(FrameError::OutstandingBytes { max: limits.max_outstanding_bytes });
        }
        self.outstanding_bytes += len;
        // Grown as chunks arrive, never reserved from the declared length.
        self.buffers.insert(id, Incoming { len, data: Vec::new() });
        Ok(None)
    }

    fn chunk(&mut self, id: u64, data: &[u8]) -> Result<Option<Event>, FrameError> {
        let incoming = self.buffers.get_mut(&id).ok_or(FrameError::UnknownBuffer(id))?;
        if (incoming.data.len() + data.len()) as u64 > incoming.len {
            return Err(FrameError::BufferOverrun { id, len: incoming.len });
        }
        incoming.data.extend_from_slice(data);
        if (incoming.data.len() as u64) < incoming.len {
            return Ok(None);
        }
        let done = self.buffers.remove(&id).map(|b| b.data).unwrap_or_default();
        self.outstanding_bytes -= done.len() as u64;
        Ok(Some(Event::Buffer { id, data: done }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small() -> Limits {
        Limits { max_message: 64, max_chunk: 16, max_buffer: 100, max_outstanding_buffers: 2, max_outstanding_bytes: 150 }
    }

    fn decode_all(limits: Limits, bytes: &[u8]) -> Result<Vec<Event>, FrameError> {
        let mut d = Decoder::new(limits);
        d.push(bytes);
        let mut out = Vec::new();
        while let Some(e) = d.next_event()? {
            out.push(e);
        }
        d.finish()?;
        Ok(out)
    }

    #[test]
    fn round_trip_every_kind() {
        let mut w = Vec::new();
        encode_message(br#"{"a":1}"#, &mut w);
        encode_buffer_begin(7, 20, &mut w);
        encode_buffer_chunk(7, &[1; 16], &mut w);
        encode_message(b"{}", &mut w);
        encode_buffer_chunk(7, &[2; 4], &mut w);
        encode_buffer_begin(8, 0, &mut w);
        encode_buffer_begin(9, 5, &mut w);
        encode_buffer_abort(9, &mut w);
        let mut data = vec![1; 16];
        data.extend([2; 4]);
        assert_eq!(
            decode_all(small(), &w).unwrap(),
            vec![
                Event::Message(br#"{"a":1}"#.to_vec()),
                Event::Message(b"{}".to_vec()),
                Event::Buffer { id: 7, data },
                Event::Buffer { id: 8, data: vec![] },
                Event::BufferAborted { id: 9 },
            ]
        );
    }

    #[test]
    fn a_framing_error_keeps_the_first_bytes_as_text() {
        let mut d = Decoder::new(Limits::default());
        d.push(b"Loading mesh...\nthen a lot more text that goes on and on and on and on and on and on and on and on");
        assert_eq!(d.next_event(), Err(FrameError::UnknownKind(b'L')));
        assert_eq!(d.failed_at().len(), CONTEXT_LEN);
        assert!(as_text(d.failed_at()).starts_with("Loading mesh...\\nthen a lot"));
        assert_eq!(as_text(&[1, 0xff, b'a']), "\\x01\\xffa");
    }

    #[test]
    fn handshake_limits_refuse_a_big_message_and_any_buffer() {
        let mut big = Vec::new();
        encode_message(&vec![b' '; 64 << 10], &mut big);
        assert!(decode_all(Limits::handshake(), &big).is_ok());
        big.clear();
        encode_message(&vec![b' '; (64 << 10) + 1], &mut big);
        assert!(matches!(decode_all(Limits::handshake(), &big), Err(FrameError::MessageTooLarge { max: 65536, .. })));
        // Only the header of a 1 MiB message is needed to refuse it.
        let mut d = Decoder::new(Limits::handshake());
        d.push(&[KIND_MESSAGE, 0, 0, 16, 0]);
        assert!(matches!(d.next_event(), Err(FrameError::MessageTooLarge { .. })));
        for len in [0u64, 1, 100] {
            let mut w = Vec::new();
            encode_buffer_begin(1, len, &mut w);
            assert!(decode_all(Limits::handshake(), &w).is_err(), "buffer of {len} bytes");
        }
    }

    #[test]
    fn limits_can_be_swapped_after_the_handshake() {
        let mut d = Decoder::new(Limits::handshake());
        let mut w = Vec::new();
        encode_message(b"{}", &mut w);
        encode_buffer_begin(1, 4, &mut w);
        encode_buffer_chunk(1, b"abcd", &mut w);
        d.push(&w);
        assert_eq!(d.next_event(), Ok(Some(Event::Message(b"{}".to_vec()))));
        d.set_limits(Limits::default());
        assert_eq!(d.next_event(), Ok(Some(Event::Buffer { id: 1, data: b"abcd".to_vec() })));
    }

    #[test]
    fn byte_at_a_time_gives_the_same_events() {
        let mut w = Vec::new();
        encode_message(b"[1,2,3]", &mut w);
        encode_buffer_begin(1, 3, &mut w);
        encode_buffer_chunk(1, b"abc", &mut w);
        let mut d = Decoder::new(small());
        let mut events = Vec::new();
        for b in &w {
            d.push(std::slice::from_ref(b));
            while let Some(e) = d.next_event().unwrap() {
                events.push(e);
            }
        }
        d.finish().unwrap();
        assert_eq!(events, vec![Event::Message(b"[1,2,3]".to_vec()), Event::Buffer { id: 1, data: b"abc".to_vec() }]);
    }

    #[test]
    fn hostile_streams_are_errors() {
        let begin = |id, len| {
            let mut w = Vec::new();
            encode_buffer_begin(id, len, &mut w);
            w
        };
        let cases: Vec<(&str, Vec<u8>, FrameError)> = vec![
            ("unknown kind", vec![9, 0, 0, 0, 0], FrameError::UnknownKind(9)),
            ("oversized message, header only", vec![1, 65, 0, 0, 0], FrameError::MessageTooLarge { len: 65, max: 64 }),
            ("u32::MAX length", vec![1, 255, 255, 255, 255], FrameError::MessageTooLarge { len: u32::MAX, max: 64 }),
            ("oversized chunk", vec![3, 25, 0, 0, 0], FrameError::ChunkTooLarge { len: 17, max: 16 }),
            ("chunk shorter than an id", vec![3, 7, 0, 0, 0], FrameError::BadLength { kind: 3, len: 7 }),
            ("begin of wrong size", vec![2, 15, 0, 0, 0], FrameError::BadLength { kind: 2, len: 15 }),
            ("abort of wrong size", vec![4, 9, 0, 0, 0], FrameError::BadLength { kind: 4, len: 9 }),
            ("buffer over max", begin(1, 101), FrameError::BufferTooLarge { id: 1, len: 101, max: 100 }),
            ("buffer declared u64::MAX", begin(1, u64::MAX), FrameError::BufferTooLarge { id: 1, len: u64::MAX, max: 100 }),
            ("too many buffers", [begin(1, 1), begin(2, 1), begin(3, 1)].concat(), FrameError::TooManyBuffers { max: 2 }),
            ("outstanding bytes", [begin(1, 100), begin(2, 51)].concat(), FrameError::OutstandingBytes { max: 150 }),
            ("duplicate begin", [begin(1, 5), begin(1, 5)].concat(), FrameError::DuplicateBuffer(1)),
            ("chunk without begin", [3, 9, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0].to_vec(), FrameError::UnknownBuffer(4)),
            ("abort without begin", [4, 8, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0].to_vec(), FrameError::UnknownBuffer(4)),
            ("truncated header", vec![1, 3, 0], FrameError::Truncated { pending: 3 }),
            ("truncated payload", vec![1, 3, 0, 0, 0, b'{'], FrameError::Truncated { pending: 6 }),
            ("ends mid buffer", begin(1, 5), FrameError::IncompleteBuffers { count: 1 }),
        ];
        for (name, bytes, want) in cases {
            assert_eq!(decode_all(small(), &bytes), Err(want), "{name}");
        }
        let mut overrun = begin(1, 3);
        encode_buffer_chunk(1, b"abcd", &mut overrun);
        assert_eq!(decode_all(small(), &overrun), Err(FrameError::BufferOverrun { id: 1, len: 3 }));
    }

    #[test]
    fn errors_are_sticky_and_stop_reading() {
        let mut d = Decoder::new(small());
        d.push(&[9, 0, 0, 0, 0]);
        assert_eq!(d.next_event(), Err(FrameError::UnknownKind(9)));
        let mut good = Vec::new();
        encode_message(b"{}", &mut good);
        d.push(&good);
        assert_eq!(d.buffered(), 0);
        assert_eq!(d.next_event(), Err(FrameError::UnknownKind(9)));
        assert_eq!(d.finish(), Err(FrameError::UnknownKind(9)));
    }

    #[test]
    fn oversize_is_refused_before_the_payload_arrives() {
        let mut d = Decoder::new(Limits::default());
        d.push(&[KIND_MESSAGE]);
        d.push(&(Limits::default().max_message + 1).to_le_bytes());
        assert!(matches!(d.next_event(), Err(FrameError::MessageTooLarge { .. })));
    }

    /// Random and mutated streams: any result is fine, a panic is not.
    #[test]
    fn garbage_never_panics() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut valid = Vec::new();
        encode_message(br#"{"kind":"notify"}"#, &mut valid);
        encode_buffer_begin(3, 40, &mut valid);
        encode_buffer_chunk(3, &[7; 16], &mut valid);
        encode_buffer_chunk(3, &[7; 16], &mut valid);
        encode_buffer_chunk(3, &[7; 8], &mut valid);
        encode_buffer_abort(3, &mut valid);
        for round in 0..20_000 {
            let bytes: Vec<u8> = if round % 2 == 0 {
                (0..next() % 64).map(|_| next() as u8).collect()
            } else {
                let mut m = valid.clone();
                for _ in 0..1 + next() % 4 {
                    let at = (next() as usize) % m.len();
                    if let Some(b) = m.get_mut(at) {
                        *b = next() as u8;
                    }
                }
                m.truncate((next() as usize) % (m.len() + 1));
                m
            };
            let mut d = Decoder::new(small());
            for piece in bytes.chunks(1 + (next() % 7) as usize) {
                d.push(piece);
                while let Ok(Some(_)) = d.next_event() {}
            }
            let _ = d.finish();
        }
    }
}
