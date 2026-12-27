//! Encryption service - database encryption management
//!
//! Uses DuckDB's native AES-256-GCM encryption with Argon2id key derivation.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use base64::Engine;
use duckdb::Connection;
use serde::Serialize;

use super::replace_database::finish_replacing_if_free;
use crate::adapters::duckdb::{
    base_config, check_key, ensure_encryption_support, is_encrypted_file, lock_database,
};
use crate::domain::{EncryptionMetadata, EncryptionStatus};

/// Default Argon2 parameters matching Python CLI
const DEFAULT_TIME_COST: u32 = 3;
const DEFAULT_MEMORY_COST: u32 = 65536; // 64 MiB
const DEFAULT_PARALLELISM: u32 = 4;
const DEFAULT_HASH_LEN: u32 = 32;

/// Encryption service for database encryption
pub struct EncryptionService {
    treeline_dir: PathBuf,
    db_path: PathBuf,
}

impl EncryptionService {
    pub fn new(treeline_dir: PathBuf, db_path: PathBuf) -> Self {
        Self {
            treeline_dir,
            db_path,
        }
    }

    fn encryption_file(&self) -> PathBuf {
        self.treeline_dir.join("encryption.json")
    }

    /// Derive encryption key from password using Argon2id
    fn derive_key(
        &self,
        password: &str,
        salt: &[u8],
        params: &crate::domain::Argon2Params,
    ) -> Result<Vec<u8>> {
        let argon2_params = argon2::Params::new(
            params.memory_cost,
            params.time_cost,
            params.parallelism,
            Some(params.hash_len as usize),
        )
        .map_err(|e| anyhow::anyhow!("Failed to create argon2 params: {:?}", e))?;

        let argon2 = argon2::Argon2::new(
            argon2::Algorithm::Argon2id,
            argon2::Version::V0x13,
            argon2_params,
        );

        let mut key = vec![0u8; params.hash_len as usize];
        argon2
            .hash_password_into(password.as_bytes(), salt, &mut key)
            .map_err(|e| anyhow::anyhow!("Failed to derive key: {:?}", e))?;

        Ok(key)
    }

    /// Get encryption status
    pub fn get_status(&self) -> Result<EncryptionStatus> {
        finish_replacing_if_free(&self.treeline_dir);
        let enc_file = self.encryption_file();
        if !enc_file.exists() {
            return Ok(EncryptionStatus::unencrypted());
        }

        let content = fs::read_to_string(&enc_file)?;
        let metadata: EncryptionMetadata = serde_json::from_str(&content)?;

        Ok(EncryptionStatus::from_metadata(&metadata))
    }

    /// A stable, non-secret identifier for this encrypted database: a hash
    /// of its salt. The salt is random per encryption and stored in plain
    /// text next to the database, so the identifier survives moving the
    /// folder and changes when the database is re-encrypted. Used to name its
    /// keychain entry.
    pub fn key_id(&self) -> Result<String> {
        use sha2::{Digest, Sha256};
        let content =
            fs::read_to_string(self.encryption_file()).context("Database is not encrypted")?;
        let metadata: EncryptionMetadata = serde_json::from_str(&content)?;
        if !metadata.encrypted || metadata.salt.is_empty() {
            anyhow::bail!("Database is not encrypted");
        }
        let digest = Sha256::digest(metadata.salt.as_bytes());
        Ok(hex::encode(&digest[..8]))
    }

    /// Check if database is encrypted
    pub fn is_encrypted(&self) -> Result<bool> {
        let status = self.get_status()?;
        Ok(status.encrypted)
    }

    /// Get the encryption key as hex string for database connections
    pub fn derive_key_for_connection(&self, password: &str) -> Result<String> {
        let enc_file = self.encryption_file();
        if !enc_file.exists() {
            anyhow::bail!("Database is not encrypted");
        }

        let content = fs::read_to_string(&enc_file)?;
        let metadata: EncryptionMetadata = serde_json::from_str(&content)?;

        if !metadata.encrypted {
            anyhow::bail!("Database is not encrypted");
        }

        let salt = base64::engine::general_purpose::STANDARD
            .decode(&metadata.salt)
            .context("Invalid salt in encryption metadata")?;

        let key = self.derive_key(password, &salt, &metadata.argon2_params)?;
        Ok(hex::encode(&key))
    }

    /// Validate that a hex-encoded key can open the encrypted database.
    ///
    /// Attempts a read-only ATTACH and runs a test query. Returns Ok(()) if
    /// the key is valid, or an error if it's wrong or the DB can't be opened.
    pub fn validate_key(&self, key_hex: &str) -> Result<()> {
        if !self.is_encrypted()? {
            anyhow::bail!("Database is not encrypted");
        }

        // On Windows a database in use can't be opened, which would make a good
        // key look wrong, and get it removed from the keychain.
        let _lock = lock_database(&self.db_path)?;
        if cfg!(windows) {
            check_key(&self.db_path, Some(key_hex))
                .map_err(|_| anyhow::anyhow!("Invalid encryption key"))?;
        }
        self.open_with(key_hex)
    }

    fn open_with(&self, key_hex: &str) -> Result<()> {
        let config = duckdb::Config::default()
            .enable_autoload_extension(false)
            .context("Failed to configure database")?;
        let conn = Connection::open_in_memory_with_flags(config)
            .context("Failed to open in-memory connection")?;
        ensure_encryption_support(&conn)?;

        conn.execute_batch(&format!(
            "ATTACH '{}' AS validate_db (ENCRYPTION_KEY '{}', READ_ONLY)",
            self.db_path.display(),
            key_hex
        ))
        .map_err(|_| anyhow::anyhow!("Invalid encryption key"))?;

        conn.execute_batch("USE validate_db")
            .map_err(|_| anyhow::anyhow!("Invalid encryption key"))?;

        conn.query_row(
            "SELECT table_name FROM information_schema.tables LIMIT 1",
            [],
            |_| Ok(()),
        )
        .map_err(|_| anyhow::anyhow!("Invalid encryption key"))?;

        Ok(())
    }

    /// Enable encryption, for everything on this computer: also older backups, and
    /// the copy that's kept for syncing with a hub.
    pub fn encrypt(
        &self,
        password: &str,
        backup_service: &super::BackupService,
    ) -> Result<EncryptResult> {
        // Held until the new file is in place. Without it, anything saved between
        // the export and the swap would be lost.
        backup_service.checkpoint()?;
        let _lock = lock_database(&self.db_path)?;

        if self.is_encrypted()? {
            anyhow::bail!("Database is already encrypted");
        }

        // Check database exists
        if !self.db_path.exists() {
            anyhow::bail!("Database file not found");
        }

        // Create backup first
        let backup = backup_service.archive(None)?;

        // Generate salt (16 bytes like Python)
        use rand::Rng;
        let salt: [u8; 16] = rand::thread_rng().gen();
        let salt_b64 = base64::engine::general_purpose::STANDARD.encode(&salt);

        // Create Argon2 params
        let argon2_params = crate::domain::Argon2Params {
            time_cost: DEFAULT_TIME_COST,
            memory_cost: DEFAULT_MEMORY_COST,
            parallelism: DEFAULT_PARALLELISM,
            hash_len: DEFAULT_HASH_LEN,
        };

        // Derive key
        let key = self.derive_key(password, &salt, &argon2_params)?;
        let key_hex = hex::encode(&key);

        self.rewrite(&self.db_path, None, Some(&key_hex))?;

        // Save encryption metadata
        let metadata = EncryptionMetadata::new_encrypted_with_params(salt_b64, argon2_params);
        let content = serde_json::to_string_pretty(&metadata)?;
        crate::files::save(&self.encryption_file(), content)?;

        // The way it's going to be opened from now on, with what was saved.
        self.derive_key_for_connection(password)
            .and_then(|key| self.open_with(&key))
            .with_context(|| {
                format!(
                    "The encrypted database can't be opened. Restore the backup {}",
                    backup.name
                )
            })?;

        // From here on nothing should be readable without the password. None of
        // this can fail the encryption, which is done.
        self.rewrite_hub_copy(None, Some(&key_hex));
        if let Err(e) = backup_service.delete(&backup.name) {
            eprintln!("{e:#}"); // It's encrypted with the others instead.
        }
        let mut unencrypted_backups = Vec::new();
        for older in backup_service.list().unwrap_or_default() {
            if let Err(e) = self.encrypt_backup(backup_service, &older.name, &key_hex) {
                eprintln!("Couldn't encrypt the backup {}: {e:#}", older.name);
                unencrypted_backups.push(older.name);
            }
        }

        Ok(EncryptResult {
            encrypted: true,
            backup_name: None,
            unencrypted_backups,
        })
    }

    /// Keep the copy of the last sync in step with the database: merging opens
    /// both with the same key. Without it, the next conflict is one big choice.
    fn rewrite_hub_copy(&self, key: Option<&str>, new_key: Option<&str>) {
        let copy = self.treeline_dir.join(".treeline.base.duckdb");
        if copy.exists()
            && is_encrypted_file(&copy) != new_key.is_some()
            && self.rewrite(&copy, key, new_key).is_err()
        {
            let _ = fs::remove_file(&copy);
        }
    }

    /// Replace a backup by an encrypted one with the same contents. Backups that
    /// are encrypted already, or that hold demo data, stay as they are.
    fn encrypt_backup(
        &self,
        backup_service: &super::BackupService,
        name: &str,
        key: &str,
    ) -> Result<()> {
        let path = backup_service.path(name);
        // In the same folder, so that swapping them is a single step.
        let work = tempfile::Builder::new()
            .prefix(super::backup::UNFINISHED)
            .tempdir_in(path.parent().unwrap())?;
        if path.extension().is_some_and(|e| e == "duckdb") {
            fs::copy(&path, work.path().join("treeline.duckdb"))?;
        } else {
            zip::ZipArchive::new(fs::File::open(&path)?)?.extract(work.path())?;
        }
        let db = work.path().join("treeline.duckdb");
        if !db.exists() || is_encrypted_file(&db) {
            return Ok(());
        }

        self.rewrite(&db, None, Some(key))?;
        fs::copy(self.encryption_file(), work.path().join("encryption.json"))?;
        let new = work.path().join("new.zip");
        super::BackupService::new(work.path().into(), "treeline.duckdb".into()).write_zip(&new)?;
        fs::rename(&new, path.with_extension("zip"))?;
        if path.extension().is_some_and(|e| e == "duckdb") {
            fs::remove_file(&path)?;
        }
        Ok(())
    }

    /// Replace the database file with a copy that has another key, or none.
    ///
    /// The original stays in place until the copy is complete and every table in
    /// it has been compared. Rows go straight from one database to the other, so
    /// nothing is written unencrypted on the way. The caller holds the lock.
    pub(super) fn rewrite(
        &self,
        path: &Path,
        key: Option<&str>,
        new_key: Option<&str>,
    ) -> Result<()> {
        // Next to the original, so that swapping them is a single step.
        let new_path = path.with_extension("duckdb.new");
        let remove_new = || {
            let _ = fs::remove_file(&new_path);
            let _ = fs::remove_file(path.with_extension("duckdb.new.wal"));
        };

        remove_new();
        // One side is always encrypted. If that can't work, another way to copy won't help.
        ensure_encryption_support(&Connection::open_in_memory_with_flags(base_config()?)?)?;
        let copied = self
            .copy_to(path, &new_path, key, new_key, copy_all_at_once)
            .or_else(|first_error| {
                remove_new();
                self.copy_to(path, &new_path, key, new_key, copy_parents_first)
                    .map_err(|_| first_error)
            });
        copied
            .and_then(|_| {
                fs::rename(&new_path, path).context("Failed to replace the database file")
            })
            .inspect_err(|_| remove_new())
    }

    fn copy_to(
        &self,
        old_path: &Path,
        new_path: &Path,
        key: Option<&str>,
        new_key: Option<&str>,
        copy: fn(&Connection) -> Result<()>,
    ) -> Result<()> {
        // IMPORTANT: Disable extension autoloading to avoid macOS code signing issues
        let config = duckdb::Config::default()
            .enable_autoload_extension(false)
            .context("Failed to configure database")?;
        let conn = Connection::open_in_memory_with_flags(config)
            .context("Failed to open in-memory connection")?;
        // One side is always encrypted, and DuckDB needs OpenSSL to write it
        ensure_encryption_support(&conn)?;

        for (path, name, key) in [(old_path, "old", key), (new_path, "new", new_key)] {
            let key = key.map_or(String::new(), |k| format!(" (ENCRYPTION_KEY '{k}')"));
            let path = path.display().to_string().replace('\'', "''");
            conn.execute_batch(&format!("ATTACH '{path}' AS {name}{key}"))
                .with_context(|| format!("Failed to open the {name} database"))?;
        }

        copy(&conn).context("Failed to copy the database")?;
        compare(&conn)?;

        // Everything must be in the file itself before it's moved.
        conn.execute_batch("CHECKPOINT new; DETACH new; DETACH old")
            .context("Failed to finish the new database")
    }

    /// Disable encryption
    pub fn decrypt(
        &self,
        password: &str,
        backup_service: &super::BackupService,
    ) -> Result<EncryptResult> {
        // Held until the new file is in place. Without it, anything saved between
        // the export and the swap would be lost.
        backup_service.checkpoint()?;
        let _lock = lock_database(&self.db_path)?;

        if !self.is_encrypted()? {
            anyhow::bail!("Database is not encrypted");
        }

        // Load metadata
        let enc_file = self.encryption_file();
        let content = fs::read_to_string(&enc_file)?;
        let metadata: EncryptionMetadata = serde_json::from_str(&content)?;

        // Derive key
        let salt = base64::engine::general_purpose::STANDARD
            .decode(&metadata.salt)
            .context("Invalid salt in encryption metadata")?;
        let key = self.derive_key(password, &salt, &metadata.argon2_params)?;
        let key_hex = hex::encode(&key);

        if cfg!(windows) {
            check_key(&self.db_path, Some(&key_hex))
                .map_err(|_| anyhow::anyhow!("Invalid password"))?;
        }

        // Verify password by attempting to read the encrypted database
        // IMPORTANT: Disable extension autoloading to avoid macOS code signing issues
        {
            let config = duckdb::Config::default()
                .enable_autoload_extension(false)
                .context("Failed to configure database")?;
            let conn = Connection::open_in_memory_with_flags(config)
                .context("Failed to open in-memory connection")?;
            // Ensure OpenSSL crypto module is available
            ensure_encryption_support(&conn)?;
            conn.execute_batch(&format!(
                "ATTACH '{}' AS enc (ENCRYPTION_KEY '{}', READ_ONLY)",
                self.db_path.display(),
                key_hex
            ))
            .map_err(|_| anyhow::anyhow!("Invalid password"))?;

            // Try to read something to verify
            conn.execute_batch("USE enc")
                .map_err(|_| anyhow::anyhow!("Invalid password"))?;
            conn.query_row(
                "SELECT table_name FROM information_schema.tables LIMIT 1",
                [],
                |_| Ok(()),
            )
            .map_err(|_| anyhow::anyhow!("Invalid password"))?;
        }

        // Create backup first
        let backup = backup_service.archive(None)?;

        self.rewrite(&self.db_path, Some(&key_hex), None)?;

        // Remove encryption metadata
        fs::remove_file(&enc_file)?;
        self.rewrite_hub_copy(Some(&key_hex), None);

        Ok(EncryptResult {
            encrypted: false,
            backup_name: Some(backup.name),
            unencrypted_backups: Vec::new(),
        })
    }
}

/// Copy everything from `old` to `new`, letting DuckDB decide the order. Handles
/// views built on other views, but not every foreign key (DuckDB issue #16785).
fn copy_all_at_once(conn: &Connection) -> Result<()> {
    Ok(conn.execute_batch("COPY FROM DATABASE old TO new")?)
}

/// Copy the structure from `old` to `new`, then the rows, with the tables that
/// foreign keys point to first.
fn copy_parents_first(conn: &Connection) -> Result<()> {
    conn.execute_batch("COPY FROM DATABASE old TO new (SCHEMA)")?;
    let mut waiting = tables(conn, "old")?;
    while !waiting.is_empty() {
        let before = waiting.len();
        let mut last_error = None;
        waiting.retain(|table| {
            conn.execute_batch(&format!(
                "INSERT INTO new.{table} SELECT * FROM old.{table}"
            ))
            .map_err(|e| last_error = Some(e))
            .is_err()
        });
        if waiting.len() == before {
            return Err(last_error.unwrap().into());
        }
    }
    Ok(())
}

/// Make sure `new` has everything `old` has, down to the contents of each row.
fn compare(conn: &Connection) -> Result<()> {
    for kind in [
        "schemas",
        "tables",
        "views",
        "indexes",
        "sequences",
        "types",
    ] {
        let count = |database: &str| -> Result<i64> {
            Ok(conn.query_row(
                &format!("SELECT count(*) FROM duckdb_{kind}() WHERE database_name = '{database}'"),
                [],
                |row| row.get(0),
            )?)
        };
        let (old, new) = (count("old")?, count("new")?);
        if old != new {
            anyhow::bail!("The copy has {new} {kind} instead of {old}. Nothing was changed.");
        }
    }
    for table in tables(conn, "old")? {
        let contents = |database: &str| -> Result<(i64, Option<String>)> {
            Ok(conn.query_row(
                &format!(
                    "SELECT count(*), sum(hash(t)::HUGEINT)::VARCHAR FROM {database}.{table} t"
                ),
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        };
        if contents("old")? != contents("new")? {
            anyhow::bail!("The copy of {table} doesn't match the original. Nothing was changed.");
        }
    }
    Ok(())
}

/// Quoted `"schema"."table"` names.
fn tables(conn: &Connection, database: &str) -> Result<Vec<String>> {
    let mut query = conn.prepare(
        r#"SELECT '"' || replace(schema_name, '"', '""') || '"."' || replace(table_name, '"', '""') || '"'
           FROM duckdb_tables() WHERE database_name = ? AND NOT internal ORDER BY 1"#,
    )?;
    let names = query.query_map([database], |row| row.get(0))?;
    Ok(names.collect::<duckdb::Result<_>>()?)
}

#[derive(Debug, Serialize)]
pub struct EncryptResult {
    /// Whether the database is now encrypted (true after encrypt, false after decrypt)
    pub encrypted: bool,
    /// The backup made before decrypting
    pub backup_name: Option<String>,
    /// Older backups that couldn't be encrypted, and are still readable
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unencrypted_backups: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_notices_any_difference() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "ATTACH ':memory:' AS old; ATTACH ':memory:' AS new;
             CREATE TABLE old.t (a DECIMAL(10, 2), b VARCHAR);
             INSERT INTO old.t VALUES (1.00, 'x'), (2.00, NULL);
             CREATE VIEW old.v AS SELECT * FROM old.t;",
        )
        .unwrap();
        copy_all_at_once(&conn).unwrap();
        compare(&conn).unwrap();

        for (change, undo) in [
            (
                "UPDATE new.t SET a = 1.01 WHERE a = 1",
                "UPDATE new.t SET a = 1 WHERE a = 1.01",
            ),
            (
                "UPDATE new.t SET b = '' WHERE b IS NULL",
                "UPDATE new.t SET b = NULL WHERE b = ''",
            ),
            (
                "INSERT INTO new.t VALUES (3, 'y')",
                "DELETE FROM new.t WHERE a = 3",
            ),
            (
                "DROP VIEW new.v",
                "CREATE VIEW new.v AS SELECT * FROM new.t",
            ),
        ] {
            conn.execute_batch(change).unwrap();
            assert!(compare(&conn).is_err(), "missed: {change}");
            conn.execute_batch(undo).unwrap();
            compare(&conn).unwrap();
        }
    }
}
