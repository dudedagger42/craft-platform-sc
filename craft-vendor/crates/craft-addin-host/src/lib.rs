//! Host side of the Craft channel: find add-ins ([`discovery`]), start and supervise them
//! ([`process`]), and talk to them ([`connection`]).
//!
//! Isolation is crash isolation, not a sandbox: an add-in runs with the user's rights.

pub mod connection;
pub mod discovery;
pub mod process;
pub mod trust;

pub use connection::{Connection, Health, Incoming, Pending, Reason, Waker, Watchdog};
pub use craft_channel;
pub use discovery::{Discovered, Manifest, ManifestFile, Status, discover};
pub use process::{AddinProcess, HostInfo, LaunchSpec, Scope, Supervisor, Transport};
pub use trust::{Pin, PinStore, TrustPolicy, TrustSpec, Verified};
