//! A mock Craft host for add-in authors: `craft-host-sim` starts an add-in folder the way
//! SolidCraft does and lets you talk to it; `craft-conform` checks it against the protocol.
//!
//! **DRAFT: the Craft add-in protocol is at major 0 and may change in any way until a design is
//! agreed.** Nothing here is a stable interface.
//!
//! The work is done by `craft-addin-host` (discovery, trust checks, the `local-1` and `stdio-1`
//! transports, the auth handshake, capability negotiation, the watchdog) and `craft-schema` (the
//! capability JSON Schemas). This crate adds the command line, a line REPL ([`repl`]), scripted
//! scenarios ([`script`]), the conformance suite ([`conform`]) and packaging ([`package`]).

pub mod check;
pub mod cli;
pub mod conform;
pub mod launch;
pub mod package;
pub mod repl;
pub mod script;
pub mod session;

/// Printed at the top of every help text and by `--version`.
pub const DRAFT: &str = "DRAFT: the Craft add-in protocol is at major 0 and may change in any way until a design is agreed.";

/// Exit codes shared by both programs.
pub mod exit {
    /// Everything passed.
    pub const OK: u8 = 0;
    /// A check, a script step or an expectation failed.
    pub const FAILED: u8 = 1;
    /// Wrong command line or unreadable input.
    pub const USAGE: u8 = 2;
    /// The add-in could not be started (blocked, untrusted, handshake failed).
    pub const NOT_STARTED: u8 = 3;
}
