//! The room state machine and the types it exchanges with its host.

mod machine;
mod types;

pub use machine::{RoomEnv, RoomMachine};
pub use types::*;
