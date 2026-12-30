//! Taking over the database of another device or a backup, or giving this one another
//! password.
//!
//! A database with a password can't be opened without its `encryption.json`. Those are
//! two files, and something can always be stopped between replacing one and the other.
//! So before the database is replaced, a note says what belongs with the new one. It
//! has the hash of that database: whoever finds a note later only does what it says if
//! exactly that database is there. If not, the old one still is, and nothing changes.
//!
//! After merging with the hub, the state of the hub that went into it belongs with the
//! new database too: that's what both have in common from then on.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::hub::{atomic_write, compute_bytes_hash, compute_file_hash};
use crate::adapters::duckdb::{drop_unfinished_changes, has_encrypted_flag, lock_database};
use crate::config::HubConfig;
use crate::domain::EncryptionMetadata;

pub(super) const DATABASE: &str = "treeline.duckdb";
pub(super) const ENCRYPTION: &str = "encryption.json";
pub(super) const NOTE: &str = "encryption.json.incoming";
/// What this device and the hub had in common the last time
pub(super) const COMMON: &str = ".treeline.base.duckdb";
/// The same for a database that's about to come. It's only there while there's a note.
pub(super) const NEXT_COMMON: &str = ".treeline.base.next.duckdb";

#[derive(Serialize, Deserialize)]
struct Note {
    /// The hash of the database this is about
    database: String,
    /// Its `encryption.json`. None if it has no password.
    encryption: Option<String>,
    /// The hash of the hub's data that's in it, which is waiting in `NEXT_COMMON`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    common: Option<String>,
}

/// Whether a database has a password. None if this isn't the start of a database.
pub(super) fn has_password(database: &[u8]) -> Option<bool> {
    let header = database.get(..21)?;
    (&header[8..12] == b"DUCK").then(|| has_encrypted_flag(header))
}

/// Fails for a database that nobody could open: it has a password, but what's needed to
/// open it with that password isn't there.
pub(super) fn check_can_be_opened(database: &[u8], encryption: Option<&[u8]>) -> Result<()> {
    if has_password(database) != Some(true) {
        return Ok(());
    }
    let about = encryption.and_then(|text| serde_json::from_slice(text).ok());
    if !about.is_some_and(|about: EncryptionMetadata| about.encrypted && !about.salt.is_empty()) {
        anyhow::bail!(
            "This data has a password, but its encryption.json is missing or damaged. \
             Without that, it can't be opened. Nothing was changed."
        );
    }
    Ok(())
}

/// Replace the database, and `encryption.json` along with it. The caller holds the lock.
pub(super) fn replace_database(
    treeline_dir: &Path,
    database: &[u8],
    encryption: Option<&[u8]>,
) -> Result<()> {
    write_note(treeline_dir, database, encryption)?;
    let path = treeline_dir.join(DATABASE);
    drop_unfinished_changes(&path)?;
    atomic_write(&path, database)?;
    follow_note(treeline_dir)
}

/// Replace the database by what came out of a merge with the hub's data. The caller holds
/// the lock. Whatever happens to sending it, `hub` is what both have in common now: if the
/// next sync compared with an older state, it would take what came with the merge for
/// something both have added.
pub(super) fn replace_by_merged(treeline_dir: &Path, merged: &[u8], hub: &[u8]) -> Result<()> {
    let encryption = match fs::read(treeline_dir.join(ENCRYPTION)) {
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        text => Some(text.context("Failed to read encryption.json")?),
    };
    let note = Note {
        database: compute_bytes_hash(merged),
        // It keeps the password it had.
        encryption: encryption
            .filter(|_| has_password(merged) == Some(true))
            .map(|text| String::from_utf8(text).context("Bad encryption.json"))
            .transpose()?,
        common: Some(compute_bytes_hash(hub)),
    };
    crate::files::save(&treeline_dir.join(NOTE), serde_json::to_string(&note)?)?;
    let mut next = fs::File::create(treeline_dir.join(NEXT_COMMON))?;
    next.write_all(hub)?;
    next.sync_all()?;
    drop(next);
    let path = treeline_dir.join(DATABASE);
    drop_unfinished_changes(&path)?;
    atomic_write(&path, merged)?;
    follow_note(treeline_dir)
}

pub(super) fn write_note(
    treeline_dir: &Path,
    database: &[u8],
    encryption: Option<&[u8]>,
) -> Result<()> {
    let encryption = match (has_password(database), encryption) {
        (Some(false), _) => None,
        (_, Some(text)) => Some(String::from_utf8(text.to_vec()).context("Bad encryption.json")?),
        // It isn't known what belongs with it, so leave what's there.
        (_, None) => return remove(&treeline_dir.join(NOTE)),
    };
    let note = Note {
        database: compute_bytes_hash(database),
        encryption,
        common: None,
    };
    crate::files::save(&treeline_dir.join(NOTE), serde_json::to_string(&note)?)
}

/// Do what's left to do, if somebody was stopped while replacing the database. The
/// caller holds the lock.
pub(super) fn follow_note(treeline_dir: &Path) -> Result<()> {
    let note_path = treeline_dir.join(NOTE);
    let text = match fs::read(&note_path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        text => text.context("Failed to read what belongs with the database")?,
    };
    let database = treeline_dir.join(DATABASE);
    // An older version can have left something else under this name.
    if let Ok(note) = serde_json::from_slice::<Note>(&text) {
        if database.exists() && compute_file_hash(&database)? == note.database {
            let path = treeline_dir.join(ENCRYPTION);
            match note.encryption {
                // The same password as before: it isn't even touched.
                Some(text) if fs::read(&path).is_ok_and(|now| now == text.as_bytes()) => {}
                Some(text) => crate::files::save(&path, text)?,
                None => remove(&path)?,
            }
            if let Some(hash) = note.common {
                save_common(treeline_dir, hash)?;
            }
        }
    }
    let _ = remove(&treeline_dir.join(NEXT_COMMON));
    // It doesn't matter if this fails. Doing it again changes nothing, and once the
    // database is another one, it isn't done anymore.
    let _ = remove(&note_path);
    Ok(())
}

fn save_common(treeline_dir: &Path, hash: String) -> Result<()> {
    let next = treeline_dir.join(NEXT_COMMON);
    // If it was stopped after this, only the hash is left to do.
    if next.exists() {
        fs::rename(&next, treeline_dir.join(COMMON)).context("Failed to save the last sync")?;
    }
    if let Some(mut hub) = HubConfig::load(treeline_dir)? {
        hub.synced(Some(hash));
        hub.save(treeline_dir)?;
    }
    Ok(())
}

/// The same, for who doesn't hold the lock.
pub fn finish_replacing(treeline_dir: &Path) -> Result<()> {
    if !treeline_dir.join(NOTE).exists() {
        return Ok(());
    }
    let _lock = lock_database(&treeline_dir.join(DATABASE))?;
    follow_note(treeline_dir)
}

/// The same, unless somebody is using the database. Then they're maybe still at it.
pub(super) fn finish_replacing_if_free(treeline_dir: &Path) {
    use fs2::FileExt;
    if !treeline_dir.join(NOTE).exists() {
        return;
    }
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(treeline_dir.join("treeline.duckdb.lock"));
    if let Ok(lock) = lock {
        if lock.try_lock_exclusive().is_ok() {
            if let Err(e) = follow_note(treeline_dir) {
                eprintln!("Couldn't finish replacing the database: {e:#}");
            }
        }
    }
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(e).with_context(|| format!("Failed to remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests;
