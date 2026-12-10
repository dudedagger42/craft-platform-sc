//! What a host accepts from an add-in, derived from what was negotiated (TRANSPORT.md 3.5):
//! default deny, so an add-in that was granted nothing that carries buffers cannot make the host
//! take one.
//!
//! The table below grows with the capability that opens a door, in the same change as that
//! capability, never after it.

use crate::frame::Limits;
use crate::message::core::CapabilityVersion;

/// Capabilities whose add-in-to-host traffic includes buffer frames.
const SENDS_BUFFERS: &[&str] = &["values", "mesh", "overlay"];

/// Capabilities whose JSON messages from the add-in can be large (fields, trial bodies, long
/// polylines). Everything else (`core`, `ui`, `addin-commands`, `workspace`) is small.
const LARGE_MESSAGES: &[&str] = &["values", "mesh", "overlay", "goals", "design"];

/// Message size for the capabilities that only send small messages.
pub const SMALL_MESSAGE: u32 = 4 << 20;

/// The limits for frames from an add-in granted `granted`, never above `ceiling` (what the host
/// is willing to take from anyone).
pub fn receive_limits(granted: &[CapabilityVersion], ceiling: Limits) -> Limits {
    let any = |names: &[&str]| granted.iter().any(|c| names.contains(&c.name.as_str()));
    let max_message = if any(LARGE_MESSAGES) { ceiling.max_message } else { ceiling.max_message.min(SMALL_MESSAGE) };
    if any(SENDS_BUFFERS) {
        Limits { max_message, ..ceiling }
    } else {
        Limits { max_message, max_chunk: 0, max_buffer: 0, max_outstanding_buffers: 0, max_outstanding_bytes: 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Decoder, FrameError, encode_buffer_begin};

    fn caps(names: &[&str]) -> Vec<CapabilityVersion> {
        names.iter().map(|n| CapabilityVersion { name: (*n).into(), major: 0, minor: 0 }).collect()
    }

    #[test]
    fn buffers_are_refused_unless_a_granted_capability_carries_them() {
        let ceiling = Limits::default();
        for names in [&["core"][..], &["core", "ui", "addin-commands", "workspace"], &["goals"]] {
            let l = receive_limits(&caps(names), ceiling);
            assert_eq!((l.max_buffer, l.max_outstanding_buffers, l.max_outstanding_bytes, l.max_chunk), (0, 0, 0, 0), "{names:?}");
            let mut d = Decoder::new(l);
            let mut w = Vec::new();
            encode_buffer_begin(1, 100_000_000, &mut w);
            d.push(&w);
            assert!(matches!(d.next_event(), Err(FrameError::BufferTooLarge { len: 100_000_000, max: 0, .. })), "{names:?}");
        }
        let l = receive_limits(&caps(&["core", "values"]), ceiling);
        assert_eq!(l, ceiling);
        let mut d = Decoder::new(l);
        let mut w = Vec::new();
        encode_buffer_begin(1, 100_000_000, &mut w);
        d.push(&w);
        assert_eq!(d.next_event(), Ok(None));
    }

    #[test]
    fn small_capabilities_get_small_messages_and_never_more_than_the_ceiling() {
        let ceiling = Limits::default();
        assert_eq!(receive_limits(&caps(&["ui"]), ceiling).max_message, SMALL_MESSAGE);
        assert_eq!(receive_limits(&caps(&["ui", "overlay"]), ceiling).max_message, ceiling.max_message);
        let tight = Limits { max_message: 1000, ..ceiling };
        assert_eq!(receive_limits(&caps(&["overlay"]), tight).max_message, 1000);
        assert_eq!(receive_limits(&caps(&["ui"]), tight).max_message, 1000);
        assert_eq!(receive_limits(&[], ceiling).max_buffer, 0);
    }
}
