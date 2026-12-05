//! The desktop app's ties to the OS, without Tauri: what the command line and
//! deep links ask for, the keychain, the Pro claim schedule, notification
//! wording, sleep inhibition and the file-manager entries. The tray, the
//! notifications themselves and the single-instance hand-off are Tauri's and
//! live in the `app` crate.

pub mod claims;
pub mod deeplink;
pub mod inhibit;
pub mod keychain;
pub mod notify;
pub mod shell;
