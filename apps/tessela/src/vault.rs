//! Where `provider:secrets` keeps what it is given (docs/adr/0028): the
//! system's own vault, the Keychain on macOS and the Secret Service on Linux.
//! Without one, nothing is kept: there is no file to fall back to.
//!
//! Every item is filed under the app that owns it. The vault cannot tell apps
//! apart by itself (on macOS its access list is per binary, and every provider
//! runs in this one), so who reaches which item is the provider's to decide.

#[cfg(test)]
use std::{collections::HashMap, sync::Mutex};

/// What a vault failing says, to whoever asked for the secret.
pub const NO_VAULT: &str = "no-vault";

pub trait Vault: Send + Sync {
    fn get(&self, owner: &str, name: &str) -> Result<Option<Vec<u8>>, String>;
    fn set(&self, owner: &str, name: &str, value: &[u8]) -> Result<(), String>;
    /// Whether there was one to delete.
    fn delete(&self, owner: &str, name: &str) -> Result<bool, String>;
}

/// The system's vault, or why there is none. It is not opened here: a vault
/// that is locked or gone is told at each use, as the call's error.
pub fn system() -> Result<Box<dyn Vault>, String> {
    #[cfg(target_os = "macos")]
    return Ok(Box::new(keychain::Keychain));
    #[cfg(target_os = "linux")]
    return Ok(Box::new(secret_service::SecretService));
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    Err(format!("{NO_VAULT}: this system has no vault tessela knows"))
}

/// For tests, and nothing else: it is gone with the process.
#[cfg(test)]
#[derive(Default)]
pub struct Memory(Mutex<HashMap<(String, String), Vec<u8>>>);

#[cfg(test)]
impl Vault for Memory {
    fn get(&self, owner: &str, name: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.lock().unwrap().get(&(owner.to_string(), name.to_string())).cloned())
    }

    fn set(&self, owner: &str, name: &str, value: &[u8]) -> Result<(), String> {
        self.0.lock().unwrap().insert((owner.to_string(), name.to_string()), value.to_vec());
        Ok(())
    }

    fn delete(&self, owner: &str, name: &str) -> Result<bool, String> {
        Ok(self.0.lock().unwrap().remove(&(owner.to_string(), name.to_string())).is_some())
    }
}

/// A vault that is not there, as on a system with none: every use says so.
pub struct Missing(pub String);

impl Vault for Missing {
    fn get(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, String> {
        Err(self.0.clone())
    }

    fn set(&self, _: &str, _: &str, _: &[u8]) -> Result<(), String> {
        Err(self.0.clone())
    }

    fn delete(&self, _: &str, _: &str) -> Result<bool, String> {
        Err(self.0.clone())
    }
}

/// The service an app's items are under, as Keychain Access shows it.
pub fn service_of(owner: &str) -> String {
    format!("tessela:{owner}")
}

#[cfg(target_os = "macos")]
mod keychain {
    use super::{NO_VAULT, Vault, service_of};
    use security_framework::passwords::{delete_generic_password, generic_password, set_generic_password, PasswordOptions};

    /// The user's login keychain, one generic password per secret: service
    /// `tessela:<owner>`, account `<name>`.
    pub struct Keychain;

    const NOT_FOUND: i32 = -25300; // errSecItemNotFound
    /// No keychain to use, or none that can be unlocked without someone there.
    const UNAVAILABLE: &[i32] = &[-25291, -25294, -25307, -25308]; // NotAvailable, NoSuchKeychain, NoDefaultKeychain, InteractionNotAllowed

    fn said(e: &security_framework::base::Error) -> String {
        if UNAVAILABLE.contains(&e.code()) {
            format!("{NO_VAULT}: the keychain is not available ({e})")
        } else {
            format!("keychain: {e}")
        }
    }

    impl Vault for Keychain {
        fn get(&self, owner: &str, name: &str) -> Result<Option<Vec<u8>>, String> {
            match generic_password(PasswordOptions::new_generic_password(&service_of(owner), name)) {
                Ok(v) => Ok(Some(v)),
                Err(e) if e.code() == NOT_FOUND => Ok(None),
                Err(e) => Err(said(&e)),
            }
        }

        fn set(&self, owner: &str, name: &str, value: &[u8]) -> Result<(), String> {
            set_generic_password(&service_of(owner), name, value).map_err(|e| said(&e))
        }

        fn delete(&self, owner: &str, name: &str) -> Result<bool, String> {
            match delete_generic_password(&service_of(owner), name) {
                Ok(()) => Ok(true),
                Err(e) if e.code() == NOT_FOUND => Ok(false),
                Err(e) => Err(said(&e)),
            }
        }
    }
}

/// Not verified: written against the crate's API and checked to compile, with
/// no Linux machine to run it on.
#[cfg(target_os = "linux")]
mod secret_service {
    use super::{NO_VAULT, Vault};
    use secret_service::blocking::SecretService as Bus;
    use secret_service::{EncryptionType, Error};
    use std::collections::HashMap;

    /// The default collection ("login" on GNOME and KDE), one item per secret,
    /// found by its attributes. The session is encrypted (Diffie-Hellman), so
    /// the value does not cross the bus in the clear.
    pub struct SecretService;

    fn said(e: Error) -> String {
        match e {
            Error::Unavailable => format!("{NO_VAULT}: no Secret Service on the session bus (gnome-keyring, KWallet, KeePassXC)"),
            Error::Locked | Error::Prompt | Error::PromptDisconnected => format!("the vault stayed locked: {e}"),
            e => format!("secret service: {e}"),
        }
    }

    fn attributes<'a>(owner: &'a str, name: &'a str) -> HashMap<&'a str, &'a str> {
        HashMap::from([("application", "tessela"), ("tessela-app", owner), ("tessela-name", name)])
    }

    fn with<T>(f: impl FnOnce(&Bus) -> Result<T, Error>) -> Result<T, String> {
        let bus = Bus::connect(EncryptionType::Dh).map_err(said)?;
        f(&bus).map_err(said)
    }

    impl Vault for SecretService {
        fn get(&self, owner: &str, name: &str) -> Result<Option<Vec<u8>>, String> {
            with(|bus| {
                let found = bus.search_items(attributes(owner, name))?;
                let Some(item) = found.unlocked.first().or(found.locked.first()) else { return Ok(None) };
                item.ensure_unlocked()?;
                item.get_secret().map(Some)
            })
        }

        fn set(&self, owner: &str, name: &str, value: &[u8]) -> Result<(), String> {
            with(|bus| {
                let collection = bus.get_default_collection()?;
                collection.ensure_unlocked()?;
                collection.create_item(&format!("Tessela: {owner}/{name}"), attributes(owner, name), value, true, "application/octet-stream")?;
                Ok(())
            })
        }

        fn delete(&self, owner: &str, name: &str) -> Result<bool, String> {
            with(|bus| {
                let found = bus.search_items(attributes(owner, name))?;
                let items: Vec<_> = found.unlocked.iter().chain(&found.locked).collect();
                for item in &items {
                    item.ensure_unlocked()?;
                    item.delete()?;
                }
                Ok(!items.is_empty())
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_is_its_owners_and_its_names() {
        let v = Memory::default();
        v.set("a", "token", b"1").unwrap();
        assert_eq!(v.get("a", "token").unwrap().as_deref(), Some(&b"1"[..]));
        assert_eq!(v.get("b", "token").unwrap(), None, "the same name under another app is another item");
        assert!(v.delete("a", "token").unwrap());
        assert!(!v.delete("a", "token").unwrap());
    }

    #[test]
    fn a_missing_vault_says_so_and_keeps_nothing() {
        let v = Missing(format!("{NO_VAULT}: none here"));
        assert!(v.set("a", "x", b"1").unwrap_err().starts_with(NO_VAULT));
        assert!(v.get("a", "x").is_err());
    }
}
