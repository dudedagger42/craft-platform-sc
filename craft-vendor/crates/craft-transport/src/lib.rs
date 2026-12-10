//! Per-launch local transport between the host and one add-in (TRANSPORT.md, options 2b and 2c).
//!
//! The host calls [`Listener::create`] before spawning the child and passes the endpoint string to it
//! out of band, then [`Listener::accept`]. The add-in calls [`connect`]. Both ends get a [`Reader`] and
//! a [`Writer`] that plug into `craft_channel::Connection::start`. No other process can use the
//! endpoint: it is owned by the current user only, and the listener is gone once `accept` returns.
#![cfg(not(target_arch = "wasm32"))]

use std::time::{Duration, Instant};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

#[cfg(windows)]
mod job;
#[cfg(windows)]
pub use job::{KillOnClose, SuspendedChild, spawn_in_job, spawn_suspended_in_job};

#[cfg(unix)]
mod pdeath;
#[cfg(unix)]
pub use pdeath::die_with_parent;

/// Windows has no parent-death signal; the host's [`KillOnClose`] job does the job from outside. Does nothing.
#[cfg(windows)]
pub fn die_with_parent(_expected_parent: Option<u32>) -> std::io::Result<()> {
    Ok(())
}

#[cfg(not(any(unix, windows)))]
compile_error!("craft-transport supports Windows and Unix only");

pub use sys::{Listener, Reader, Writer, connect};

/// Who connected, as reported by the operating system at connect time. Evidence, not proof: the caller
/// still compares `pid` with the child it spawned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Peer {
    /// Process id of the connecting process. `None` where the OS does not report it.
    pub pid: Option<u32>,
    /// Unix user id of the connecting process. Always `None` on Windows, where the DACL decides who may connect.
    pub uid: Option<u32>,
}

/// 16 random bytes as 32 lowercase hex characters.
fn random_name() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(format!("no random bytes for the endpoint name: {e}")))?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
        out.push(char::from_digit(u32::from(b & 15), 16).unwrap_or('0'));
    }
    Ok(out)
}

/// Time left until `deadline`, or `None` when it has passed.
fn remaining(deadline: Instant) -> Option<Duration> {
    deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())
}

fn timed_out() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::TimedOut, "no add-in connected before the deadline")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_32_hex_and_differ() {
        let a = random_name().unwrap();
        let b = random_name().unwrap();
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(a, b);
    }
}
