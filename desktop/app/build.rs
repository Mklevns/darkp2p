// Each app command becomes an `allow-<name>` permission; the window's
// capability (capabilities/main.json) grants exactly those.
include!("src/command_names.rs");

// Standard base64, for the updater key: Tauri's updater takes the minisign
// public-key file base64-encoded.
fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n =
            chunk.iter().fold(0u32, |acc, b| (acc << 8) | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

// The pinned updater key and, when known, the onion address of the update
// site go into the binary (src/update.rs). Without the key file the app
// builds, and says that it cannot update itself.
fn update_inputs() {
    let keys = std::path::Path::new("../packaging/keys");
    let key = keys.join("updater.pub");
    let onion = keys.join("onion-host");
    println!("cargo::rerun-if-changed={}", key.display());
    println!("cargo::rerun-if-changed={}", onion.display());
    if let Ok(bytes) = std::fs::read(&key) {
        let text = String::from_utf8_lossy(&bytes);
        let line = text.lines().last().unwrap_or_default();
        if line.len() == 56 && line.starts_with("RW") {
            println!("cargo::rustc-env=DARKP2P_UPDATER_PUBKEY={}", base64(&bytes));
        } else {
            println!("cargo::error=packaging/keys/updater.pub is not a minisign public key");
        }
    }
    if let Ok(text) = std::fs::read_to_string(&onion) {
        let host = text.trim();
        let name = host.strip_suffix(".onion").unwrap_or_default();
        if name.len() == 56
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
        {
            println!("cargo::rustc-env=DARKP2P_UPDATE_ONION={host}");
        } else {
            println!("cargo::error=packaging/keys/onion-host is not a v3 onion host name");
        }
    }
}

fn main() {
    update_inputs();
    let manifest = tauri_build::AppManifest::new().commands(COMMANDS);
    if let Err(e) = tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest)) {
        println!("cargo::error={e:#}");
    }
}
