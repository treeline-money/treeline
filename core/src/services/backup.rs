//! Backup service - database backup management
//!
//! Creates ZIP archives containing the database and config files,
//! compatible with the Python CLI backup format.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Utc;
use serde::Serialize;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use super::replace_database::{
    check_can_be_opened, follow_note, has_password, write_note, DATABASE, ENCRYPTION,
};
use crate::adapters::duckdb::{
    check_key, drop_unfinished_changes, lock_database, DuckDbRepository, WRONG_KEY,
};
use crate::config::HubConfig;
use crate::domain::BackupMetadata;

/// Files that are still being made start with this. They only outlive that when
/// the computer or Treeline stops halfway.
pub(crate) const UNFINISHED: &str = ".unfinished-";

/// Config files to include in backup (relative to treeline dir)
const CONFIG_FILES: &[&str] = &[SETTINGS, ENCRYPTION];
const SETTINGS: &str = "settings.json";

/// The database in a backup, and the files that came with it
fn read_backup(path: &Path) -> Result<(Vec<u8>, Vec<(String, Vec<u8>)>)> {
    let mut file = File::open(path)?;
    let mut contents = Vec::new();
    // Older ones are only the database.
    if !path.extension().is_some_and(|kind| kind == "zip") {
        file.read_to_end(&mut contents)?;
        return Ok((contents, Vec::new()));
    }
    let (mut database, mut files) = (None, Vec::new());
    let mut archive = ZipArchive::new(file)?;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let mut contents = Vec::new();
        file.read_to_end(&mut contents)?;
        if file.name().ends_with(".duckdb") {
            database = Some(contents);
        } else {
            files.push((file.name().to_string(), contents));
        }
    }
    let database = database.context("There's no database in this backup")?;
    Ok((database, files))
}

/// Backup service for database backup management
///
/// The repository is optional - if provided, create() will checkpoint
/// before copying to ensure WAL data is flushed. For operations that
/// don't need the database (list, restore, clear), use new() without
/// a repository.
pub struct BackupService {
    treeline_dir: PathBuf,
    db_filename: String,
    repository: Option<Arc<DuckDbRepository>>,
}

impl BackupService {
    /// Create a new BackupService without repository access.
    ///
    /// Use this for operations that don't need database access (list, restore, clear).
    /// Note: create() will skip checkpointing when called without a repository.
    pub fn new(treeline_dir: PathBuf, db_filename: String) -> Self {
        Self {
            treeline_dir,
            db_filename,
            repository: None,
        }
    }

    /// Create a new BackupService with repository access.
    ///
    /// This enables checkpointing before backup to ensure WAL data is flushed.
    pub fn new_with_repository(
        treeline_dir: PathBuf,
        db_filename: String,
        repository: Arc<DuckDbRepository>,
    ) -> Self {
        Self {
            treeline_dir,
            db_filename,
            repository: Some(repository),
        }
    }

    fn backups_dir(&self) -> PathBuf {
        self.treeline_dir.join("backups")
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.backups_dir().join(name)
    }

    pub(crate) fn delete(&self, name: &str) -> Result<()> {
        fs::remove_file(self.path(name)).with_context(|| format!("Failed to delete {name}"))
    }

    /// Create a backup of the database and config files as a ZIP archive
    ///
    /// If a repository is available, this method first forces a checkpoint
    /// to flush any pending WAL data to the main database file, ensuring
    /// backup consistency.
    pub fn create(&self, max_backups: Option<usize>) -> Result<BackupMetadata> {
        self.checkpoint()?;
        let db_path = self.treeline_dir.join(&self.db_filename);
        if !db_path.exists() {
            anyhow::bail!("Database file not found");
        }
        // Nothing else may write to the file while it's copied. Windows wouldn't
        // allow it to be read, and elsewhere the copy could be half old, half new.
        let _lock = lock_database(&db_path)?;
        self.archive(max_backups)
    }

    /// Flush the WAL to the main database file, so that a backup contains all
    /// committed data. Skipped without a repository. Takes the database lock.
    pub(crate) fn checkpoint(&self) -> Result<()> {
        match &self.repository {
            Some(repo) => repo.checkpoint(),
            None => Ok(()),
        }
    }

    /// Write the backup itself, without touching the database lock, so callers
    /// that already hold it can use this.
    pub(crate) fn archive(&self, max_backups: Option<usize>) -> Result<BackupMetadata> {
        let backups_dir = self.backups_dir();
        fs::create_dir_all(&backups_dir)?;
        // The lock is held, so nobody is working on these any more.
        for entry in fs::read_dir(&backups_dir)?.flatten() {
            if entry.file_name().to_string_lossy().starts_with(UNFINISHED) {
                let _ = fs::remove_file(entry.path()).or_else(|_| fs::remove_dir_all(entry.path()));
            }
        }

        if !self.treeline_dir.join(&self.db_filename).exists() {
            anyhow::bail!("Database file not found");
        }

        let now = Utc::now();
        let timestamp = now.format("%Y-%m-%dT%H-%M-%S");
        let micros = now.timestamp_subsec_micros();
        let backup_name = format!("treeline-{}-{:06}.zip", timestamp, micros);
        let backup_path = backups_dir.join(&backup_name);

        self.write_zip(&backup_path)?;

        let metadata = fs::metadata(&backup_path)?;
        let size_bytes = metadata.len();

        // Apply retention policy
        if let Some(max) = max_backups {
            self.apply_retention(max)?;
        }

        Ok(BackupMetadata {
            name: backup_name,
            created_at: Utc::now(),
            size_bytes,
        })
    }

    /// Everything a backup needs to be opened again: the database, and the
    /// config files, one of which an encrypted database can't be read without.
    /// It only gets its name when it's complete, so that half a backup is never
    /// taken for a whole one.
    pub(crate) fn write_zip(&self, path: &Path) -> Result<()> {
        let mut unfinished = tempfile::Builder::new()
            .prefix(UNFINISHED)
            .tempfile_in(path.parent().unwrap_or(Path::new(".")))
            .context("Failed to create backup file")?;
        self.write_zip_to(unfinished.as_file_mut())?;
        unfinished.as_file().sync_all()?;
        unfinished
            .persist(path)
            .context("Failed to save the backup file")?;
        Ok(())
    }

    fn write_zip_to(&self, file: &mut File) -> Result<()> {
        let mut zip = ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        // Add database file
        zip.start_file(&self.db_filename, options)?;
        let mut db_file = File::open(self.treeline_dir.join(&self.db_filename))?;
        let mut buffer = Vec::new();
        db_file.read_to_end(&mut buffer)?;
        zip.write_all(&buffer)?;

        // Add config files if they exist
        for config_file in CONFIG_FILES {
            let config_path = self.treeline_dir.join(config_file);
            if config_path.exists() {
                zip.start_file(*config_file, options)?;
                let mut cf = File::open(&config_path)?;
                buffer.clear();
                cf.read_to_end(&mut buffer)?;
                zip.write_all(&buffer)?;
            }
        }

        zip.finish()?;
        Ok(())
    }

    /// List all backups (both .zip and legacy .duckdb formats)
    pub fn list(&self) -> Result<Vec<BackupMetadata>> {
        let backups_dir = self.backups_dir();
        if !backups_dir.exists() {
            return Ok(Vec::new());
        }

        let mut backups = Vec::new();
        for entry in fs::read_dir(&backups_dir)? {
            let entry = entry?;
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str());

            // Support both .zip (new) and .duckdb (legacy) formats
            if ext != Some("zip") && ext != Some("duckdb") {
                continue;
            }

            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();

            if !name.starts_with("treeline-") {
                continue;
            }

            let metadata = fs::metadata(&path)?;
            let size_bytes = metadata.len();

            // Parse timestamp from filename
            let created_at = self.parse_backup_time(&name);

            backups.push(BackupMetadata {
                name,
                created_at,
                size_bytes,
            });
        }

        backups.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(backups)
    }

    /// Parse creation time from backup filename
    fn parse_backup_time(&self, backup_name: &str) -> chrono::DateTime<Utc> {
        // Extract timestamp part: "treeline-TIMESTAMP.zip" or "treeline-TIMESTAMP.duckdb".
        // Those made before a restore are "treeline-pre-restore-TIMESTAMP.zip".
        let ts = backup_name
            .strip_prefix("treeline-pre-restore-")
            .or_else(|| backup_name.strip_prefix("treeline-"))
            .and_then(|s| s.strip_suffix(".zip").or_else(|| s.strip_suffix(".duckdb")));

        if let Some(ts) = ts {
            // Try with microseconds first, then without
            chrono::NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H-%M-%S-%f")
                .or_else(|_| chrono::NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H-%M-%S"))
                .map(|dt| dt.and_utc())
                .unwrap_or_else(|_| Utc::now())
        } else {
            Utc::now()
        }
    }

    /// Whether the database in a backup has the same password as this key is made from,
    /// or none if there's no key.
    pub(crate) fn opens_with(&self, backup_name: &str, key: Option<&str>) -> Result<bool> {
        let path = self.backups_dir().join(backup_name);
        anyhow::ensure!(path.exists(), "Backup not found: {backup_name}");
        let (database, _) = read_backup(&path)?;
        if has_password(&database) != Some(key.is_some()) {
            return Ok(false);
        }
        let dir = tempfile::TempDir::new()?;
        let copy = dir.path().join("backup.duckdb");
        fs::write(&copy, &database)?;
        match check_key(&copy, key) {
            Err(e) if e.to_string() == WRONG_KEY => Ok(false),
            opened => opened.map(|()| true),
        }
    }

    /// Restore from a backup
    pub fn restore(&self, backup_name: &str) -> Result<()> {
        let backup_path = self.backups_dir().join(backup_name);
        if !backup_path.exists() {
            anyhow::bail!("Backup not found: {}", backup_name);
        }

        let db_path = self.treeline_dir.join(&self.db_filename);

        // Nothing else may use the database while its file is replaced.
        let _lock = lock_database(&db_path)?;
        follow_note(&self.treeline_dir)?;

        // All of it first: if the backup is damaged, nothing has changed yet.
        let (database, files) = read_backup(&backup_path)?;
        let encryption = files.iter().find(|(name, _)| name == ENCRYPTION);
        let encryption = encryption.map(|(_, text)| text.as_slice());
        // The demo has no password. That file is always about the real database.
        let demo = self.db_filename != DATABASE;
        if !demo {
            check_can_be_opened(&database, encryption)?;
        } else if has_password(&database) == Some(true) {
            anyhow::bail!("This backup has a password, so it isn't one of the demo's");
        }

        // Create a backup of current state first
        if db_path.exists() {
            let now = Utc::now();
            let timestamp = now.format("%Y-%m-%dT%H-%M-%S");
            let micros = now.timestamp_subsec_micros();
            let pre_restore_backup =
                format!("treeline-pre-restore-{}-{:06}.zip", timestamp, micros);
            self.write_zip(&self.backups_dir().join(&pre_restore_backup))?;
        }

        if !demo {
            // The next sync has to know that what's missing here wasn't deleted. Before
            // anything is replaced: it would delete that everywhere if this gets stopped.
            // The other way around, it only brings back what the bank sent.
            if let Some(mut hub) = HubConfig::load(&self.treeline_dir)? {
                hub.restored = true;
                hub.save(&self.treeline_dir)?;
            }
            write_note(&self.treeline_dir, &database, encryption)?;
        }
        drop_unfinished_changes(&db_path)?;
        crate::files::save(&db_path, &database).context("Failed to restore backup")?;
        if !demo {
            follow_note(&self.treeline_dir)?;
        }
        let _changing = crate::files::changing_settings();
        for (name, contents) in files.iter().filter(|(name, _)| name != ENCRYPTION) {
            crate::files::save(&self.treeline_dir.join(name), contents)?;
        }
        let settings = self.treeline_dir.join(SETTINGS);
        let zip = backup_name.ends_with(".zip");
        if zip && settings.exists() && !files.iter().any(|(name, _)| name == SETTINGS) {
            fs::remove_file(settings)?;
        }
        Ok(())
    }

    /// Clear all backups (both .zip and legacy .duckdb)
    pub fn clear(&self) -> Result<ClearResult> {
        let backups = self.list()?;
        let count = backups.len() as i64;

        for backup in &backups {
            let path = self.backups_dir().join(&backup.name);
            fs::remove_file(path)?;
        }

        Ok(ClearResult { deleted: count })
    }

    fn apply_retention(&self, max_backups: usize) -> Result<()> {
        let mut backups = self.list()?;

        while backups.len() > max_backups {
            if let Some(oldest) = backups.pop() {
                let path = self.backups_dir().join(&oldest.name);
                fs::remove_file(path)?;
            }
        }

        Ok(())
    }
}

#[derive(Debug, Serialize)]
pub struct ClearResult {
    pub deleted: i64,
}
