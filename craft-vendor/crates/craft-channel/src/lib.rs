//! The Craft add-in channel.
//!
//! An add-in is a child process; the host talks to it over the child's stdin and stdout with
//! length-prefixed frames ([`frame`]). JSON messages ([`message`]) carry the `core@1` capability
//! and every capability negotiated on top of it ([`negotiate`]); large data travels as buffer
//! frames referenced by id. [`Outbox`] decides what goes on the wire next so that cancel and
//! shutdown never wait behind a buffer.

pub mod auth;
pub mod commands;
pub mod design;
pub mod frame;
pub mod goals;
pub mod grant;
pub mod message;
pub mod negotiate;
pub mod outbox;
pub mod overlay;
pub mod pair;
pub mod seek;
pub mod stream;
pub mod ui;
pub mod workspace;

pub use frame::{Decoder, Event, FrameError, Limits};
pub use message::{Envelope, Failure, Remedy};
pub use negotiate::{Negotiated, negotiate};
pub use outbox::{Outbox, Priority};
