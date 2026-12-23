//! Keychain service - OS keychain integration for encryption key storage
//!
//! Stores the derived encryption key in the OS keychain so that the desktop app,
//! CLI, and MCP server can all access encrypted databases without env vars or
//! repeated password prompts.
//!
//! Uses the `keyring` crate for cross-platform support:
//! - macOS: Keychain Services
//! - Windows: Credential Manager
//! - Linux: kernel keyutils (persistent) / Secret Service

use anyhow::{Context, Result};

use crate::services::EncryptionService;

const SERVICE: &str = "treeline";
const USER: &str = "encryption-key";

/// Overrides the keychain service name. For tests only: the keychain entry is
/// global, so tests that store or delete it would otherwise wipe the real
/// key of whoever runs them.
pub const SERVICE_ENV: &str = "TL_KEYCHAIN_SERVICE";

fn service() -> String {
    match std::env::var(SERVICE_ENV) {
        Ok(service) if !service.is_empty() => service,
        _ => SERVICE.to_string(),
    }
}

/// The shared entry earlier Treeline versions used for whichever
/// database stored a key last. Still the first place keys are read from and
/// written to, so the main database keeps working with older versions and
/// needs no new keychain permission prompts.
fn shared_entry() -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(&service(), USER)
}

/// An entry for one database, used when the shared entry holds another
/// database's key.
fn database_entry(key_id: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(&service(), &format!("{}-{}", USER, key_id))
}

fn read(entry: keyring::Result<keyring::Entry>) -> Option<String> {
    entry.ok()?.get_password().ok()
}

fn write(entry: keyring::Result<keyring::Entry>, key_hex: &str) -> Result<()> {
    entry
        .context("Failed to access OS keychain")?
        .set_password(key_hex)
        .context("Failed to store key in OS keychain")
}

fn remove(entry: keyring::Result<keyring::Entry>) -> Result<()> {
    match entry
        .context("Failed to access OS keychain")?
        .delete_credential()
    {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(anyhow::anyhow!(
            "Failed to delete key from OS keychain: {}",
            e
        )),
    }
}

/// Stores, finds and removes database encryption keys in the OS keychain.
///
/// Keys are kept per database: a key is only ever replaced or deleted by the
/// database it belongs to, so working with a second database (a test, a demo,
/// another folder with TL_DB_PASSWORD) can't overwrite or delete the main
/// database's key.
pub struct KeychainService;

impl KeychainService {
    /// The stored key that opens this database, if any. Checks the shared
    /// entry, then this database's own entry. Never deletes another
    /// database's key; a broken key in this database's own entry is removed.
    pub fn get_key_for(encryption: &EncryptionService) -> Option<String> {
        if let Some(key) = read(shared_entry()) {
            if encryption.validate_key(&key).is_ok() {
                return Some(key);
            }
        }
        let key_id = encryption.key_id().ok()?;
        let key = read(database_entry(&key_id))?;
        if encryption.validate_key(&key).is_ok() {
            Some(key)
        } else {
            let _ = remove(database_entry(&key_id));
            None
        }
    }

    /// Store this database's key. Uses the shared entry when it's empty or
    /// already holds this key; otherwise (it holds another database's key)
    /// uses this database's own entry and leaves the shared one alone.
    pub fn store_key_for(encryption: &EncryptionService, key_hex: &str) -> Result<()> {
        match read(shared_entry()) {
            None => write(shared_entry(), key_hex),
            Some(existing) if existing == key_hex => Ok(()),
            Some(_) => write(database_entry(&encryption.key_id()?), key_hex),
        }
    }

    /// Remove this database's key (locking). The shared entry is only cleared
    /// if its key opens this database.
    pub fn delete_key_for(encryption: &EncryptionService) -> Result<()> {
        if let Ok(key_id) = encryption.key_id() {
            remove(database_entry(&key_id))?;
        }
        if let Some(key) = read(shared_entry()) {
            if encryption.validate_key(&key).is_ok() {
                remove(shared_entry())?;
            }
        }
        Ok(())
    }

    /// Remove a key once its database is decrypted, when the database can no
    /// longer validate keys: `key_id` and `key_hex` must be taken before
    /// decrypting. The shared entry is only cleared if it holds exactly this key.
    pub fn forget_key(key_id: &str, key_hex: &str) -> Result<()> {
        remove(database_entry(key_id))?;
        if read(shared_entry()).as_deref() == Some(key_hex) {
            remove(shared_entry())?;
        }
        Ok(())
    }

    /// Check if the OS keychain is functional on this system.
    ///
    /// Probes the keychain with a get operation. Returns true if the keychain
    /// responds (even with NoEntry), false if it's unavailable.
    pub fn is_available() -> bool {
        let entry = match shared_entry() {
            Ok(e) => e,
            Err(_) => return false,
        };
        match entry.get_password() {
            Ok(_) => true,
            Err(keyring::Error::NoEntry) => true,
            Err(_) => false,
        }
    }
}
