//! The vector files this crate is checked against, pinned by hash. A change to
//! either one fails here until the pin is updated on purpose, after the other
//! tests pass against the new file: the desktop client cannot drift from the
//! web and Android clients without someone noticing.

mod common;

use protocol::bytes::to_hex;
use sha2::{Digest, Sha256};

fn sha256_of(name: &str) -> String {
    let path = common::vectors_dir().join(name);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    to_hex(&Sha256::digest(&bytes))
}

#[test]
fn web_vectors_are_the_pinned_ones() {
    assert_eq!(
        sha256_of("v3.json"),
        "49ddfc979fe853906899eb3966c2b55e11896a0ba8a8d03f7e514961e52e2fea",
        "test/vectors/v3.json changed: run the protocol tests against it, then update this pin"
    );
}

#[test]
fn android_vectors_are_the_pinned_ones() {
    assert_eq!(
        sha256_of("android-v3.json"),
        "d453eaab37c7b31e55ce96ec3605a486f4a1d8d56a8a17e7fa458f48daf0218e",
        "test/vectors/android-v3.json changed: run the protocol tests against it, then update this pin"
    );
}
