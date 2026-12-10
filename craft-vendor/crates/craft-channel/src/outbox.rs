//! What goes on the wire next.
//!
//! Frames leave in this order: urgent messages (cancel, shutdown), then normal messages, then
//! one chunk of the buffer being sent. A writer takes one frame at a time, so a cancel queued
//! during a long buffer transfer is the next frame written: it waits behind at most one chunk.
//! Buffers go one after another, so this side never has more than one buffer outstanding.

use std::collections::VecDeque;
use std::sync::Arc;

use thiserror::Error;

use crate::frame::{self, Limits};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Urgent,
    Normal,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SendError {
    #[error("message of {len} bytes is over the peer's {max}-byte limit")]
    MessageTooLarge { len: usize, max: u32 },
    #[error("buffer of {len} bytes is over the peer's {max}-byte limit")]
    BufferTooLarge { len: usize, max: u64 },
}

struct Outgoing {
    id: u64,
    data: Arc<[u8]>,
    sent: usize,
    begun: bool,
}

pub struct Outbox {
    peer: Limits,
    urgent: VecDeque<Vec<u8>>,
    normal: VecDeque<Vec<u8>>,
    buffers: VecDeque<Outgoing>,
    next_id: u64,
}

impl Outbox {
    /// `peer` is what the receiving side accepts.
    pub fn new(peer: Limits) -> Self {
        Self { peer, urgent: VecDeque::new(), normal: VecDeque::new(), buffers: VecDeque::new(), next_id: 1 }
    }

    /// Applies the limits the peer announced in its hello.
    pub fn set_peer_limits(&mut self, peer: Limits) {
        self.peer = peer;
    }

    pub fn send_message(&mut self, json: &[u8], priority: Priority) -> Result<(), SendError> {
        if json.len() > self.peer.max_message as usize {
            return Err(SendError::MessageTooLarge { len: json.len(), max: self.peer.max_message });
        }
        let mut f = Vec::with_capacity(frame::HEADER_LEN + json.len());
        frame::encode_message(json, &mut f);
        match priority {
            Priority::Urgent => self.urgent.push_back(f),
            Priority::Normal => self.normal.push_back(f),
        }
        Ok(())
    }

    /// Queues a buffer and returns the id messages use to refer to it.
    pub fn send_buffer(&mut self, data: impl Into<Arc<[u8]>>) -> Result<u64, SendError> {
        let data = data.into();
        if data.len() as u64 > self.peer.max_buffer {
            return Err(SendError::BufferTooLarge { len: data.len(), max: self.peer.max_buffer });
        }
        let id = self.next_id;
        self.next_id += 1;
        self.buffers.push_back(Outgoing { id, data, sent: 0, begun: false });
        Ok(id)
    }

    /// Stops sending a buffer. If part of it went out, the peer is told with an urgent abort.
    /// Returns false when the id is not queued (unknown or already sent).
    pub fn abort_buffer(&mut self, id: u64) -> bool {
        let Some(at) = self.buffers.iter().position(|b| b.id == id) else { return false };
        if let Some(b) = self.buffers.remove(at)
            && b.begun
        {
            let mut f = Vec::new();
            frame::encode_buffer_abort(id, &mut f);
            self.urgent.push_back(f);
        }
        true
    }

    pub fn is_empty(&self) -> bool {
        self.urgent.is_empty() && self.normal.is_empty() && self.buffers.is_empty()
    }

    pub fn next_frame(&mut self) -> Option<Vec<u8>> {
        if let Some(f) = self.urgent.pop_front().or_else(|| self.normal.pop_front()) {
            return Some(f);
        }
        let max_chunk = (self.peer.max_chunk as usize).max(1);
        let b = self.buffers.front_mut()?;
        let mut f = Vec::new();
        if !b.begun {
            b.begun = true;
            frame::encode_buffer_begin(b.id, b.data.len() as u64, &mut f);
            if b.data.is_empty() {
                self.buffers.pop_front();
            }
            return Some(f);
        }
        let end = (b.sent + max_chunk).min(b.data.len());
        frame::encode_buffer_chunk(b.id, b.data.get(b.sent..end).unwrap_or_default(), &mut f);
        b.sent = end;
        if end == b.data.len() {
            self.buffers.pop_front();
        }
        Some(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Decoder, Event};

    fn drain(outbox: &mut Outbox, limits: Limits) -> Vec<Event> {
        let mut d = Decoder::new(limits);
        let mut events = Vec::new();
        while let Some(f) = outbox.next_frame() {
            d.push(&f);
            while let Some(e) = d.next_event().unwrap() {
                events.push(e);
            }
        }
        d.finish().unwrap();
        events
    }

    #[test]
    fn urgent_before_normal_before_buffers() {
        let limits = Limits { max_chunk: 4, ..Limits::default() };
        let mut o = Outbox::new(limits);
        let id = o.send_buffer(b"0123456789".to_vec()).unwrap();
        o.send_message(b"1", Priority::Normal).unwrap();
        o.send_message(b"2", Priority::Urgent).unwrap();
        o.send_message(b"3", Priority::Normal).unwrap();
        assert_eq!(
            drain(&mut o, limits),
            vec![
                Event::Message(b"2".to_vec()),
                Event::Message(b"1".to_vec()),
                Event::Message(b"3".to_vec()),
                Event::Buffer { id, data: b"0123456789".to_vec() },
            ]
        );
        assert!(o.is_empty());
    }

    #[test]
    fn empty_buffer_is_one_frame() {
        let mut o = Outbox::new(Limits::default());
        let id = o.send_buffer(Vec::new()).unwrap();
        assert_eq!(drain(&mut o, Limits::default()), vec![Event::Buffer { id, data: vec![] }]);
    }

    #[test]
    fn abort_mid_transfer_tells_the_peer_and_before_start_does_not() {
        let limits = Limits { max_chunk: 2, ..Limits::default() };
        let mut o = Outbox::new(limits);
        let a = o.send_buffer(b"aaaaaa".to_vec()).unwrap();
        let b = o.send_buffer(b"bb".to_vec()).unwrap();
        let mut d = Decoder::new(limits);
        for _ in 0..2 {
            d.push(&o.next_frame().unwrap());
        }
        assert!(o.abort_buffer(a));
        assert!(o.abort_buffer(b));
        assert!(!o.abort_buffer(b));
        let mut events = Vec::new();
        while let Some(f) = o.next_frame() {
            d.push(&f);
            while let Some(e) = d.next_event().unwrap() {
                events.push(e);
            }
        }
        d.finish().unwrap();
        assert_eq!(events, vec![Event::BufferAborted { id: a }]);
    }

    #[test]
    fn peer_limits_are_respected_when_sending() {
        let limits = Limits { max_message: 2, max_buffer: 3, ..Limits::default() };
        let mut o = Outbox::new(limits);
        assert_eq!(o.send_message(b"123", Priority::Normal), Err(SendError::MessageTooLarge { len: 3, max: 2 }));
        assert_eq!(o.send_buffer(vec![0; 4]), Err(SendError::BufferTooLarge { len: 4, max: 3 }));
        assert!(o.is_empty());
    }
}
