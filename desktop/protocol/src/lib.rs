//! The darkp2p/v3 core: frame codec, control messages, link parsing, keys,
//! safety number, relay budget, backoff, candidate policy and the room state
//! machine.
//!
//! This crate is pure. It does no I/O and has no async runtime: time and
//! randomness are passed in, and the state machine returns effects for the
//! `transport` crate to carry out. `scripts/check-purity.sh` enforces this in CI
//! by refusing I/O and runtime crates in its dependency tree and `std::net`,
//! `std::fs`, `std::process`, `std::env` and `std::thread` in its source.
//!
//! It is a port of Android's `:protocol` module, which is itself a port of the
//! web client's inline script, and is checked against both clients' test
//! vectors (`test/vectors/`).

pub mod backoff;
pub mod budget;
pub mod bytes;
pub mod candidates;
pub mod constants;
pub mod ctrl;
pub mod frame;
pub mod json;
pub mod link;
pub mod room;
pub mod sas;
pub mod signaling;
pub mod transfers;
