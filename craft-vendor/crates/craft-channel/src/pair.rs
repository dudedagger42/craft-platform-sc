//! An in-process pair of endpoints joined by the real framing, for tests of both sides.

use crate::frame::{Decoder, Event, FrameError, Limits};
use crate::outbox::Outbox;

pub struct Endpoint {
    pub outbox: Outbox,
    decoder: Decoder,
}

impl Endpoint {
    pub fn new(own: Limits, peer: Limits) -> Self {
        Self { outbox: Outbox::new(peer), decoder: Decoder::new(own) }
    }

    /// Moves one frame from this endpoint to `to`. `Ok(None)` with nothing queued here, else the
    /// event that frame completed on the other side, if any.
    pub fn transmit_one(&mut self, to: &mut Endpoint) -> Result<Option<Option<Event>>, FrameError> {
        let Some(frame) = self.outbox.next_frame() else { return Ok(None) };
        to.decoder.push(&frame);
        to.decoder.next_event().map(Some)
    }

    /// Moves frames until this side's outbox is empty; returns the events delivered.
    pub fn flush_to(&mut self, to: &mut Endpoint) -> Result<Vec<Event>, FrameError> {
        let mut events = Vec::new();
        while let Some(delivered) = self.transmit_one(to)? {
            events.extend(delivered);
        }
        Ok(events)
    }
}

pub struct Pair {
    pub host: Endpoint,
    pub addin: Endpoint,
}

impl Pair {
    pub fn new(limits: Limits) -> Self {
        Self { host: Endpoint::new(limits, limits), addin: Endpoint::new(limits, limits) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{Envelope, core};

    #[test]
    fn cancel_during_a_200_mb_buffer_arrives_within_one_frame() {
        let mut pair = Pair::new(Limits::default());
        let big: Vec<u8> = (0..200u32 << 20).map(|i| i as u8).collect();
        let id = pair.host.outbox.send_buffer(big).unwrap();
        for _ in 0..10 {
            assert_eq!(pair.host.transmit_one(&mut pair.addin).unwrap(), Some(None));
        }

        let cancel = Envelope::notify(core::CANCEL, &core::Cancel { request: 4 });
        let (json, priority) = cancel.encode().unwrap();
        pair.host.outbox.send_message(&json, priority).unwrap();
        let next = pair.host.transmit_one(&mut pair.addin).unwrap();
        let Some(Some(Event::Message(got))) = next else { panic!("cancel was not the next frame: {next:?}") };
        assert_eq!(Envelope::decode(&got).unwrap(), cancel);

        let rest = pair.host.flush_to(&mut pair.addin).unwrap();
        assert!(matches!(rest.as_slice(), [Event::Buffer { id: got, data }] if *got == id && data.len() == 200 << 20));
    }

    #[test]
    fn both_directions_at_once() {
        let mut pair = Pair::new(Limits::default());
        let ping = Envelope::request(1, core::PING, &serde_json::json!({}));
        let (json, priority) = ping.encode().unwrap();
        pair.host.outbox.send_message(&json, priority).unwrap();
        let pong = Envelope::ok(1, &serde_json::json!({}));
        let (json, priority) = pong.encode().unwrap();
        pair.addin.outbox.send_message(&json, priority).unwrap();
        assert_eq!(pair.host.flush_to(&mut pair.addin).unwrap(), vec![Event::Message(ping.encode().unwrap().0)]);
        assert_eq!(pair.addin.flush_to(&mut pair.host).unwrap(), vec![Event::Message(pong.encode().unwrap().0)]);
    }
}
