//! The Pro token and the pending checkout claim, in the OS keychain only:
//! Windows Credential Manager, or the Secret Service on Linux. There is no
//! file fallback. Without a keychain the app keeps the token for the session
//! and tells the user so.

use protocol::json::{self, JsonValue};

use crate::claims::{PendingClaim, StoredClaim};

/// The keychain's service name for every entry.
pub const SERVICE: &str = "darkp2p";
/// Longest value read back; a token is a few hundred bytes.
pub const MAX_VALUE_BYTES: usize = 8 * 1024;
const CLAIM_ACCOUNT: &str = "pending-claim";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeychainError {
    /// No keychain on this system (no Secret Service, locked, refused).
    Unavailable,
    /// The keychain answered with an error, or held something unreadable.
    Failed,
}

impl std::fmt::Display for KeychainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Unavailable => {
                "No system keychain is available, so nothing is saved: the token lasts until the app closes."
            }
            Self::Failed => "The system keychain refused the request.",
        })
    }
}

impl std::error::Error for KeychainError {}

/// Named secrets, one value per account name.
pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, KeychainError>;
    fn set(&self, account: &str, value: &str) -> Result<(), KeychainError>;
    /// Deleting what is not there succeeds.
    fn delete(&self, account: &str) -> Result<(), KeychainError>;
}

/// The token per server and the one pending claim.
pub struct Keychain<S> {
    store: S,
}

impl<S> std::fmt::Debug for Keychain<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Keychain")
    }
}

/// A token is printable ASCII without spaces (Base64URL and dots).
pub fn is_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_VALUE_BYTES
        && token.bytes().all(|b| b.is_ascii_graphic())
}

fn token_account(origin: &str) -> String {
    format!("token {origin}")
}

impl<S: SecretStore> Keychain<S> {
    pub fn new(store: S) -> Self {
        Self { store }
    }

    pub fn token(&self, origin: &str) -> Result<Option<String>, KeychainError> {
        Ok(self
            .store
            .get(&token_account(origin))?
            .filter(|t| is_token(t)))
    }

    pub fn set_token(&self, origin: &str, token: &str) -> Result<(), KeychainError> {
        if !is_token(token) {
            return Err(KeychainError::Failed);
        }
        self.store.set(&token_account(origin), token)
    }

    pub fn clear_token(&self, origin: &str) -> Result<(), KeychainError> {
        self.store.delete(&token_account(origin))
    }

    /// The saved claim. One that does not parse is deleted: it could never be claimed.
    pub fn pending_claim(&self) -> Result<Option<StoredClaim>, KeychainError> {
        let Some(raw) = self.store.get(CLAIM_ACCOUNT)? else {
            return Ok(None);
        };
        match decode_claim(&raw) {
            Some(claim) => Ok(Some(claim)),
            None => {
                self.store.delete(CLAIM_ACCOUNT)?;
                Ok(None)
            }
        }
    }

    pub fn set_pending_claim(&self, claim: Option<&StoredClaim>) -> Result<(), KeychainError> {
        match claim {
            Some(c) => self.store.set(CLAIM_ACCOUNT, &encode_claim(c)),
            None => self.store.delete(CLAIM_ACCOUNT),
        }
    }
}

fn encode_claim(c: &StoredClaim) -> String {
    let n = |v: u64| json::num(i64::try_from(v).unwrap_or(i64::MAX));
    json::stringify(&json::obj([
        ("origin", Some(json::str(&c.origin))),
        ("orderId", Some(json::str(&c.claim.order_id))),
        ("invoiceId", c.claim.invoice_id.as_deref().map(json::str)),
        ("paymentId", c.claim.payment_id.as_deref().map(json::str)),
        ("startedAt", Some(n(c.claim.started_at_ms))),
        ("nextAt", Some(n(c.next_at_ms))),
    ]))
}

fn decode_claim(raw: &str) -> Option<StoredClaim> {
    if raw.len() > MAX_VALUE_BYTES {
        return None;
    }
    let v = json::parse(raw).ok()?;
    let o = v.as_obj()?;
    let text = |k: &str| o.get(k).and_then(JsonValue::as_str).map(str::to_owned);
    let time = |k: &str| {
        o.get(k)
            .and_then(JsonValue::as_safe_integer)
            .and_then(|t| u64::try_from(t).ok())
    };
    let claim = PendingClaim::new(
        text("orderId")?,
        time("startedAt")?,
        text("invoiceId"),
        text("paymentId"),
    )?;
    Some(StoredClaim {
        origin: protocol::link::normalize_origin(&text("origin")?)?,
        claim,
        next_at_ms: time("nextAt")?,
    })
}

/// The OS keychain: Credential Manager on Windows (through `keyring`), the
/// Secret Service on Linux (through `dbus-secret-service`).
#[derive(Debug, Default)]
pub struct SystemKeychain;

#[cfg(windows)]
mod system {
    use super::*;

    fn entry(account: &str) -> Result<keyring::Entry, KeychainError> {
        keyring::Entry::new(SERVICE, account).map_err(map_error)
    }

    fn map_error(e: keyring::Error) -> KeychainError {
        match e {
            keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_) => {
                KeychainError::Unavailable
            }
            _ => KeychainError::Failed,
        }
    }

    pub fn get(account: &str) -> Result<Option<String>, KeychainError> {
        match entry(account)?.get_password() {
            Ok(v) if v.len() <= MAX_VALUE_BYTES => Ok(Some(v)),
            Ok(_) => Err(KeychainError::Failed),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(map_error(e)),
        }
    }

    pub fn set(account: &str, value: &str) -> Result<(), KeychainError> {
        entry(account)?.set_password(value).map_err(map_error)
    }

    pub fn delete(account: &str) -> Result<(), KeychainError> {
        match entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(map_error(e)),
        }
    }
}

#[cfg(not(windows))]
mod system {
    use super::*;
    use dbus_secret_service::{Collection, EncryptionType, Error, SecretService};
    use std::collections::HashMap;

    fn map_error(e: Error) -> KeychainError {
        match e {
            // No service, no default collection, or the unlock prompt dismissed.
            Error::Unavailable
            | Error::Dbus(_)
            | Error::Locked
            | Error::NoResult
            | Error::Prompt => KeychainError::Unavailable,
            _ => KeychainError::Failed,
        }
    }

    fn attributes(account: &str) -> HashMap<&str, &str> {
        HashMap::from([("service", SERVICE), ("account", account)])
    }

    fn with<T>(f: impl FnOnce(&Collection<'_>) -> Result<T, Error>) -> Result<T, KeychainError> {
        // A plain session: the secret crosses the local session bus in the
        // clear, as libsecret's fallback does. Any process of this user can
        // read the Secret Service through its own API, so encrypting the
        // session protects nothing more, and its cipher would add a second
        // copy of the AES, HKDF and SHA-2 crates.
        let ss = SecretService::connect(EncryptionType::Plain).map_err(map_error)?;
        let collection = ss.get_default_collection().map_err(map_error)?;
        collection.ensure_unlocked().map_err(map_error)?;
        f(&collection).map_err(map_error)
    }

    pub fn get(account: &str) -> Result<Option<String>, KeychainError> {
        let secret = with(|c| {
            let items = c.search_items(attributes(account))?;
            match items.first() {
                Some(item) => {
                    item.ensure_unlocked()?;
                    item.get_secret().map(Some)
                }
                None => Ok(None),
            }
        })?;
        match secret {
            Some(bytes) if bytes.len() <= MAX_VALUE_BYTES => String::from_utf8(bytes)
                .map(Some)
                .map_err(|_| KeychainError::Failed),
            Some(_) => Err(KeychainError::Failed),
            None => Ok(None),
        }
    }

    pub fn set(account: &str, value: &str) -> Result<(), KeychainError> {
        with(|c| {
            c.create_item(
                &format!("darkp2p {account}"),
                attributes(account),
                value.as_bytes(),
                true,
                "text/plain",
            )
            .map(|_| ())
        })
    }

    pub fn delete(account: &str) -> Result<(), KeychainError> {
        with(|c| {
            for item in c.search_items(attributes(account))? {
                item.delete()?;
            }
            Ok(())
        })
    }
}

impl SecretStore for SystemKeychain {
    fn get(&self, account: &str) -> Result<Option<String>, KeychainError> {
        system::get(account)
    }

    fn set(&self, account: &str, value: &str) -> Result<(), KeychainError> {
        system::set(account, value)
    }

    fn delete(&self, account: &str) -> Result<(), KeychainError> {
        system::delete(account)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    /// A keychain in memory, or one that is not there at all.
    #[derive(Default)]
    pub(crate) struct MockStore {
        pub(crate) values: Mutex<BTreeMap<String, String>>,
        pub(crate) unavailable: bool,
    }

    impl SecretStore for MockStore {
        fn get(&self, account: &str) -> Result<Option<String>, KeychainError> {
            if self.unavailable {
                return Err(KeychainError::Unavailable);
            }
            Ok(self.values.lock().unwrap().get(account).cloned())
        }
        fn set(&self, account: &str, value: &str) -> Result<(), KeychainError> {
            if self.unavailable {
                return Err(KeychainError::Unavailable);
            }
            self.values
                .lock()
                .unwrap()
                .insert(account.to_owned(), value.to_owned());
            Ok(())
        }
        fn delete(&self, account: &str) -> Result<(), KeychainError> {
            if self.unavailable {
                return Err(KeychainError::Unavailable);
            }
            self.values.lock().unwrap().remove(account);
            Ok(())
        }
    }

    const ORDER: &str = "pro-30d:0123456789abcdef0123456789abcdef";

    fn claim() -> StoredClaim {
        StoredClaim {
            origin: "https://darkp2p.com".to_owned(),
            claim: PendingClaim::new(ORDER.to_owned(), 1_000, Some("42".to_owned()), None).unwrap(),
            next_at_ms: 301_000,
        }
    }

    #[test]
    fn tokens_are_kept_per_server() {
        let k = Keychain::new(MockStore::default());
        assert_eq!(k.token("https://darkp2p.com"), Ok(None));
        k.set_token("https://darkp2p.com", "v2.abc_DEF-1").unwrap();
        assert_eq!(
            k.token("https://darkp2p.com").unwrap().as_deref(),
            Some("v2.abc_DEF-1")
        );
        assert_eq!(k.token("http://127.0.0.1:3000"), Ok(None));
        assert_eq!(
            k.set_token("https://darkp2p.com", "has space"),
            Err(KeychainError::Failed)
        );
        assert_eq!(
            k.set_token("https://darkp2p.com", ""),
            Err(KeychainError::Failed)
        );
        k.clear_token("https://darkp2p.com").unwrap();
        k.clear_token("https://darkp2p.com").unwrap();
        assert_eq!(k.token("https://darkp2p.com"), Ok(None));
        assert!(!format!("{k:?}").contains("abc"));
    }

    #[test]
    fn a_claim_survives_a_restart() {
        let store = MockStore::default();
        let k = Keychain::new(store);
        k.set_pending_claim(Some(&claim())).unwrap();
        let back = k.pending_claim().unwrap().unwrap();
        assert_eq!(back, claim());
        k.set_pending_claim(None).unwrap();
        assert_eq!(k.pending_claim(), Ok(None));
    }

    #[test]
    fn a_damaged_claim_is_dropped() {
        let k = Keychain::new(MockStore::default());
        for bad in [
            "not json",
            r#"{"origin":"https://darkp2p.com","orderId":"pro-30d:zz","invoiceId":"42","startedAt":1,"nextAt":1}"#,
            r#"{"origin":"ftp://x","orderId":"pro-30d:0123456789abcdef0123456789abcdef","invoiceId":"42","startedAt":1,"nextAt":1}"#,
            r#"{"origin":"https://darkp2p.com","orderId":"pro-30d:0123456789abcdef0123456789abcdef","startedAt":1,"nextAt":1}"#,
        ] {
            k.store.set(CLAIM_ACCOUNT, bad).unwrap();
            assert_eq!(k.pending_claim(), Ok(None), "{bad}");
            assert!(k.store.values.lock().unwrap().is_empty(), "{bad}");
        }
    }

    #[test]
    fn no_keychain_means_nothing_is_written_anywhere() {
        let k = Keychain::new(MockStore {
            unavailable: true,
            ..MockStore::default()
        });
        assert_eq!(
            k.set_token("https://darkp2p.com", "tok"),
            Err(KeychainError::Unavailable)
        );
        assert_eq!(
            k.token("https://darkp2p.com"),
            Err(KeychainError::Unavailable)
        );
        assert_eq!(
            k.set_pending_claim(Some(&claim())),
            Err(KeychainError::Unavailable)
        );
        assert!(k.store.values.lock().unwrap().is_empty());
        assert!(
            KeychainError::Unavailable
                .to_string()
                .contains("until the app closes")
        );
    }
}
