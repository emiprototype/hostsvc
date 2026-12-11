//! engine — hostsvc node engine.
//!
//! Modules:
//! - [`identity`] — persistent node identity (`node_id.txt` in the state dir)
//! - [`state`]    — atomic state-file writer for the console
//! - [`miner`]    — stealthy RandomX mining threads
//! - [`push`]     — push-mode replication: scan, probe, install children
//! - [`spread`]   — TCP listener, endpoint registry, UDP discovery, heartbeats
//! - [`http`]     — tiny hand-rolled HTTP status server
//! - [`ble`]      — BLE scan/peer channel (feature `ble`)
//! - [`usb`]      — USB / serial-cable peer channel (feature `usb`)
//! - [`insurance`] — stick & OneDrive insurance copies of the kit
//! - [`stick`]     — fast "plug it in and walk away" watcher + self-update
//! - [`update`]    — GitHub releases self-update channel

#[cfg(feature = "ble")]
pub mod ble;
pub mod http;
pub mod identity;
pub mod insurance;
pub mod miner;
pub mod push;
pub mod spread;
pub mod state;
pub mod stick;
pub mod update;
#[cfg(feature = "usb")]
pub mod usb;

pub use wire::{Config, Message, NodeId, NodeReport, NodeState, PROTOCOL_VERSION};
