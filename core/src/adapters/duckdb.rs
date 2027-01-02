//! DuckDB repository implementation

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use fs2::FileExt;

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use duckdb::{params, Connection};
use rust_decimal::Decimal;
use sqlparser::dialect::DuckDbDialect;
use sqlparser::parser::Parser;

use super::undo;
use crate::domain::{
    Account, AllocationPart, AutoTagRule, BalanceSnapshot, Holding, HoldingsSnapshot, Transaction,
};
use crate::services::{AccountFields, MigrationService, RuleFields, TagChange, TransactionFields};

/// What `row_to_transaction` reads, in this order
const TRANSACTION_COLUMNS: &str =
    "transaction_id, account_id, amount, description, notes, transaction_date::VARCHAR,
     posted_date::VARCHAR, to_json(tags)::VARCHAR, external_ids, deleted_at, parent_transaction_id,
     created_at::VARCHAR, updated_at::VARCHAR, csv_fingerprint, csv_batch_id, is_manual,
     tags_auto_applied, sf_id, sf_posted, sf_amount, sf_description, sf_transacted_at, sf_pending,
     sf_extra, lf_id, lf_account_id, lf_amount, lf_currency, lf_date::VARCHAR, lf_merchant,
     lf_description, lf_is_pending";

/// What `row_to_account` reads, in this order
const ACCOUNT_COLUMNS: &str = "a.account_id, a.name, a.nickname, a.account_type, a.currency,
     a.external_ids, a.institution_name, a.institution_url, a.institution_domain,
     a.created_at::VARCHAR, a.updated_at::VARCHAR,
     (SELECT balance FROM sys_balance_snapshots bs
      WHERE bs.account_id = a.account_id
      ORDER BY bs.snapshot_time DESC LIMIT 1),
     a.classification, a.is_manual,
     a.sf_id, a.sf_name, a.sf_currency, a.sf_balance, a.sf_available_balance,
     a.sf_balance_date, a.sf_org_name, a.sf_org_url, a.sf_org_domain, a.sf_extra,
     a.lf_id, a.lf_name, a.lf_institution_name, a.lf_institution_logo,
     a.lf_provider, a.lf_currency, a.lf_status";

/// Number of database connections this process has opened. Each one is a
/// fresh DuckDB instance (plus attach/decrypt for encrypted files), so tests
/// use this to keep hot paths like sync from regressing to one per row.
static CONNECTIONS_OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// See [`CONNECTIONS_OPENED`].
pub fn connections_opened() -> u64 {
    CONNECTIONS_OPENED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Optional cap on how much memory each DuckDB database instance may use,
/// e.g. `TL_DUCKDB_MEMORY_LIMIT=96MB`. Unset means DuckDB's default (80% of
/// physical RAM), which is right for desktops but lets a hub on a small VM
/// (256 MB) get OOM-killed mid-sync. With a cap, DuckDB evicts buffers or
/// spills to disk instead of growing past it.
pub const MEMORY_LIMIT_ENV: &str = "TL_DUCKDB_MEMORY_LIMIT";

/// DuckDB config shared by every connection this repository opens.
///
/// IMPORTANT: extension autoloading stays disabled to avoid macOS code
/// signing issues (cached extensions in ~/.duckdb/extensions may have
/// different Team IDs).
///
/// It also doesn't put changes in the database file by itself when there are many.
/// That's done once, at the end: see [`undo`].
pub(crate) fn base_config() -> Result<duckdb::Config> {
    let mut config = duckdb::Config::default()
        .enable_autoload_extension(false)?
        .with("checkpoint_threshold", "1TB")?;
    if let Ok(limit) = std::env::var(MEMORY_LIMIT_ENV) {
        let limit = limit.trim();
        if !limit.is_empty() {
            config = config.max_memory(limit).with_context(|| {
                format!("Invalid {MEMORY_LIMIT_ENV} value '{limit}' (expected a size like 96MB)")
            })?;
        }
    }
    Ok(config)
}

/// How much memory there is, in bytes: of the container, if it has a limit. DuckDB knows that
/// on every system, because it takes 80% of it if it isn't told otherwise.
pub fn memory_of_this_computer() -> Result<u64> {
    let conn = Connection::open_in_memory()?;
    let most: String =
        conn.query_row("SELECT current_setting('memory_limit')", [], |r| r.get(0))?;
    let (number, unit) = most.split_once(' ').context("No size")?;
    let unit = ["bytes", "KiB", "MiB", "GiB", "TiB"]
        .iter()
        .position(|u| *u == unit)
        .with_context(|| format!("Unknown size: {most}"))?;
    Ok((number.parse::<f64>()? * 1024f64.powi(unit as i32) / 0.8) as u64)
}

/// Take a database's filesystem lock, waiting for whoever holds it. Released
/// when the returned file is dropped.
///
/// Everything that reads or writes the database, or replaces its file, holds
/// this lock, so the app, CLI and hub never collide. It isn't reentrant: taking
/// it twice, even in one process, waits forever.
///
/// If somebody was cut off halfway through a save, that's undone first.
pub(crate) fn lock_database(db_path: &Path) -> Result<File> {
    let lock = lock(&db_path.with_extension("duckdb.lock"), File::lock_exclusive)?;
    undo::undo_half_save(db_path)?;
    Ok(lock)
}

/// The same for who only reads the file itself. Others can do that at the same time.
pub(crate) fn lock_database_shared(db_path: &Path) -> Result<File> {
    loop {
        let lock = lock(&db_path.with_extension("duckdb.lock"), FileExt::lock_shared)?;
        if !undo::is_half_saved(db_path) {
            return Ok(lock);
        }
        drop(lock);
        drop(lock_database(db_path)?);
    }
}

fn lock(lock_path: &Path, how: fn(&File) -> std::io::Result<()>) -> Result<File> {
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)
        .map_err(|e| anyhow!("Failed to open lock file {}: {}", lock_path.display(), e))?;

    how(&lock_file).map_err(|e| anyhow!("Failed to lock {}: {}", lock_path.display(), e))?;

    Ok(lock_file)
}

fn attach(
    conn: &Connection,
    path: &Path,
    name: &str,
    key: Option<&str>,
    read_only: bool,
) -> duckdb::Result<()> {
    let key = key.map(|key| format!("ENCRYPTION_KEY '{key}'"));
    let read_only = read_only.then(|| "READ_ONLY".to_string());
    let options: Vec<String> = key.into_iter().chain(read_only).collect();
    let options = match options.is_empty() {
        true => String::new(),
        false => format!(" ({})", options.join(", ")),
    };
    let path = path.display().to_string().replace('\'', "''");
    conn.execute_batch(&format!("ATTACH '{path}' AS {name}{options}"))
}

/// Make sure `new` has everything `old` has, down to the contents of each row.
pub(crate) fn compare(conn: &Connection) -> Result<()> {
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
pub(crate) fn tables(conn: &Connection, database: &str) -> Result<Vec<String>> {
    let mut query = conn.prepare(
        r#"SELECT '"' || replace(schema_name, '"', '""') || '"."' || replace(table_name, '"', '""') || '"'
           FROM duckdb_tables() WHERE database_name = ? AND NOT internal ORDER BY 1"#,
    )?;
    let names = query.query_map([database], |row| row.get(0))?;
    Ok(names.collect::<duckdb::Result<_>>()?)
}

/// Ensure the DuckDB connection has full encryption support (not just read-only).
///
/// DuckDB 1.4.2+ disabled mbedtls for write encryption (CVE-2025-64429) and requires
/// the OpenSSL crypto module from the httpfs extension. Without it, ATTACH with
/// ENCRYPTION_KEY fails on write operations with "read-only crypto module" error.
///
/// This function installs and loads httpfs if needed. It's safe to call multiple times —
/// if httpfs is already loaded, it's a no-op. The INSTALL command downloads the extension
/// from DuckDB's CDN on first use and caches it in ~/.duckdb/extensions/. If that fails,
/// it's tried again for a few seconds: DuckDB itself gives up after half a second.
///
/// Note: This is NOT autoloading. Extension autoloading is disabled to avoid macOS code
/// signing issues with cached extensions. This is an explicit, controlled install+load
/// that only happens during encryption operations.
pub fn ensure_encryption_support(conn: &Connection) -> Result<()> {
    let mut waits = [1, 2, 4].into_iter();
    loop {
        // Keep INSTALL before LOAD: trying LOAD first (to skip INSTALL) made
        // `tl encrypt` hang on Windows CI.
        let installed = {
            // One at a time. When two install it at once, DuckDB deletes the file one of
            // them is loading, and macOS can wait forever to check its signature.
            let _lock = lock_extensions();
            conn.execute_batch("INSTALL httpfs")
        };
        let Err(error) = conn.execute_batch("LOAD httpfs") else {
            return Ok(());
        };
        // Another try only helps if it wasn't downloaded, or if another program that uses
        // DuckDB just replaced it.
        let another_try = match &installed {
            Err(e) => e.to_string().contains(NOT_DOWNLOADED),
            Ok(()) => error.to_string().contains("not found"),
        };
        match waits.next().filter(|_| another_try) {
            Some(seconds) => std::thread::sleep(std::time::Duration::from_secs(seconds)),
            None => return Err(no_encryption_support(installed.err().unwrap_or(error))),
        }
    }
}

/// Wait until nobody else on this computer installs an extension. Without a home folder,
/// or if it can't be written, DuckDB can't install anything either, and says so.
fn lock_extensions() -> Option<File> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    let folder = Path::new(&home).join(".duckdb");
    std::fs::create_dir_all(&folder).ok()?;
    lock(&folder.join("treeline-install.lock"), File::lock_exclusive).ok()
}

/// How DuckDB starts an error about a download
const NOT_DOWNLOADED: &str = "Failed to download";

fn no_encryption_support(error: duckdb::Error) -> anyhow::Error {
    let error = error.to_string();
    let first_line = error.lines().next().unwrap_or_default();
    if !first_line.contains(NOT_DOWNLOADED) {
        return anyhow!("DuckDB's httpfs extension, which Treeline needs for encryption, doesn't work: {first_line}");
    }
    // It ends with "(ERROR ...)", or the first line with "(HTTP ...)".
    let reason = error.rsplit_once("(ERROR ").or(first_line.rsplit_once('('));
    let reason = reason.and_then(|(_, reason)| reason.split_once(')'));
    let reason = reason.map_or(first_line, |(reason, _)| reason);
    anyhow!(
        "Treeline needs to download DuckDB's httpfs extension for encryption, and that failed: \
         {reason}. Check your internet connection and try again."
    )
}

/// Whether a database file is encrypted. False for one that doesn't exist.
pub(crate) fn is_encrypted_file(db_path: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 21];
    let read = File::open(db_path).and_then(|mut file| file.read_exact(&mut header));
    read.is_ok() && has_encrypted_flag(&header)
}

/// Whether something was stopped after saving a change, but before that was in the
/// database file itself (it's in the `.wal` file next to it).
///
/// Opening the database again brings the change back. But if it's closed without
/// using the table's indexes, DuckDB (1.4.5, also 1.5.6) forgets to add it to those:
/// `WHERE sf_id = ...` doesn't find the row anymore, and the next sync adds it again.
/// A `CHECKPOINT` right after opening does it properly.
pub fn has_unfinished_changes(db_path: &Path) -> bool {
    std::fs::metadata(wal_path(db_path)).is_ok_and(|file| file.len() > 0)
}

/// The size of an empty database. Anything in it takes a whole block more.
const EMPTY: u64 = 3 * 4096;

fn is_new(db_path: &Path) -> bool {
    std::fs::metadata(db_path).is_ok_and(|file| file.len() <= EMPTY)
        && !has_unfinished_changes(db_path)
}

/// A new database that couldn't be written, on a full disk for example. DuckDB can't open
/// it anymore, and nothing can be in it.
fn drop_unfinished_file(db_path: &Path) {
    let too_short = std::fs::metadata(db_path).is_ok_and(|file| (1..EMPTY).contains(&file.len()));
    if too_short && !has_unfinished_changes(db_path) && !undo::exists(db_path) {
        let _ = std::fs::remove_file(db_path);
    }
}

/// Before the database file is replaced by another one: DuckDB would make the
/// unfinished changes to that one instead. The caller holds the lock.
pub(crate) fn drop_unfinished_changes(db_path: &Path) -> std::io::Result<()> {
    undo::forget(db_path)?;
    let _ = std::fs::remove_dir_all(trial_path(db_path));
    match std::fs::remove_file(wal_path(db_path)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Where a copy of the database is for a moment, to see whether it opens
fn trial_path(db_path: &Path) -> PathBuf {
    let mut trial = db_path.as_os_str().to_owned();
    trial.push(".trial");
    trial.into()
}

/// Copy the database to this folder. It has the same name there, because SQL can have
/// that in it. The caller holds the lock.
fn copy_with_changes(db_path: &Path, folder: &Path) -> Result<PathBuf> {
    let copy = folder.join(db_path.file_name().context("No database")?);
    std::fs::copy(db_path, &copy).context("Failed to copy the database")?;
    // What's saved, but not yet in the database file itself
    if has_unfinished_changes(db_path) {
        std::fs::copy(wal_path(db_path), wal_path(&copy))?;
    }
    Ok(copy)
}

fn wal_path(db_path: &Path) -> PathBuf {
    let mut wal = db_path.as_os_str().to_owned();
    wal.push(".wal");
    wal.into()
}

/// The start of a database file says whether the rest is encrypted.
pub(crate) fn has_encrypted_flag(header: &[u8]) -> bool {
    &header[8..12] == b"DUCK" && header[20] & 1 == 1
}

/// What DuckDB says about a key that isn't the one of the database
pub(crate) const WRONG_KEY: &str = "Wrong encryption key";

/// Check that a database can be opened with this key (or without one), without
/// DuckDB ever touching the file unless it can.
///
/// Needed on Windows, where DuckDB keeps a file open after failing to open it:
/// one mistyped password, and nothing in the process could use the database
/// until a restart. Wrong keys are tried on a copy of the file's main header,
/// which is all DuckDB needs to recognize them.
///
/// Anything unexpected passes, and is left for DuckDB to report.
pub(crate) fn check_key(db_path: &Path, encryption_key: Option<&str>) -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::collections::HashSet;
    use std::io::Read;
    use std::sync::Mutex;

    const HEADER_SIZE: usize = 4096;
    static KNOWN_GOOD: Mutex<Option<HashSet<[u8; 32]>>> = Mutex::new(None);

    let mut header = [0u8; HEADER_SIZE];
    let read = File::open(db_path).and_then(|mut file| file.read_exact(&mut header));
    if read.is_err() || &header[8..12] != b"DUCK" {
        return Ok(()); // Not created yet, or not a database
    }
    let key = match (has_encrypted_flag(&header), encryption_key) {
        (false, None) => return Ok(()),
        (false, Some(_)) => anyhow::bail!("The database is not encrypted, but a key was given"),
        (true, None) => anyhow::bail!("The database is encrypted, but no key was given"),
        (true, Some(key)) => key,
    };

    // The main header never changes, so each key needs checking only once.
    let id: [u8; 32] = Sha256::new()
        .chain_update(header)
        .chain_update(key)
        .finalize()
        .into();
    let known_good =
        |ids: &Option<HashSet<[u8; 32]>>| ids.as_ref().is_some_and(|s| s.contains(&id));
    if known_good(&KNOWN_GOOD.lock().unwrap()) {
        return Ok(());
    }

    let copy = tempfile::NamedTempFile::new()?.into_temp_path();
    std::fs::write(&copy, header)?;
    let conn = Connection::open_in_memory_with_flags(base_config()?)?;
    ensure_encryption_support(&conn)?;
    let attached = conn.execute_batch(&format!(
        "ATTACH '{}' AS header_check (ENCRYPTION_KEY '{}', READ_ONLY)",
        copy.display(),
        key
    ));
    match attached {
        Err(e) if e.to_string().contains(WRONG_KEY) => anyhow::bail!(WRONG_KEY),
        // With the right key it fails too, for want of the rest of the file.
        _ => {
            let mut ids = KNOWN_GOOD.lock().unwrap();
            ids.get_or_insert_with(HashSet::new).insert(id);
            Ok(())
        }
    }
}

/// Parse SQL with the DuckDB dialect, catching malformed queries early.
///
/// Returns `None` for a bare DuckDB-specific command sqlparser can't parse
/// (CHECKPOINT, VACUUM) — valid, but with no AST to inspect. Every query path
/// that classifies read vs write runs this and derives from the AST it
/// returns, so leading comments or unusual whitespace can't change how a
/// query is gated or shaped.
fn parse_statements(sql: &str) -> Result<Option<Vec<sqlparser::ast::Statement>>> {
    // CHECKPOINT / VACUUM are valid DuckDB but sqlparser can't parse them, so
    // we skip parsing — but ONLY when the whole string is that single command.
    // A prefix match ("CHECKPOINT ; DROP ...") would let a second statement
    // ride along unparsed and unclassified, so require a bare command: no
    // embedded semicolons, keyword optionally followed by a database name.
    let bare = sql.trim().trim_end_matches(';').trim();
    if !bare.contains(';') {
        let first = bare.split_whitespace().next().unwrap_or("");
        if first.eq_ignore_ascii_case("CHECKPOINT") || first.eq_ignore_ascii_case("VACUUM") {
            return Ok(None);
        }
    }

    let dialect = DuckDbDialect {};
    let statements = Parser::parse_sql(&dialect, sql).map_err(|e| {
        // Clean up the error message - remove redundant prefix
        // Tauri will add "Failed to execute query:" wrapper
        let msg = e.to_string();
        let cleaned = msg.trim_start_matches("sql parser error: ");
        anyhow!("{}", cleaned)
    })?;
    Ok(Some(statements))
}

/// Whether every parsed statement only reads data (SELECT/WITH, DESCRIBE,
/// SHOW, EXPLAIN). Used to gate read-only paths and to shape results
/// (rows vs. affected count) on read-write paths.
fn statements_are_read_only(statements: &[sqlparser::ast::Statement]) -> bool {
    !statements.is_empty() && statements.iter().all(statement_is_read_only)
}

pub fn is_read_only(sql: &str) -> Result<bool> {
    Ok(parse_statements(sql)?.is_some_and(|statements| statements_are_read_only(&statements)))
}

fn statement_is_read_only(s: &sqlparser::ast::Statement) -> bool {
    use sqlparser::ast::Statement;
    match s {
        Statement::Query(_)
        | Statement::ExplainTable { .. }
        | Statement::ShowTables { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowVariable { .. }
        | Statement::ShowVariables { .. }
        | Statement::ShowFunctions { .. }
        | Statement::ShowDatabases { .. } => true,
        // `EXPLAIN <stmt>` only plans (read-only), but `EXPLAIN ANALYZE <stmt>`
        // actually RUNS <stmt> — so it's read-only only if the inner one is.
        Statement::Explain {
            analyze, statement, ..
        } => !analyze || statement_is_read_only(statement),
        _ => false,
    }
}

/// Up to which day an account has something from its bank
#[derive(Debug, Clone, Copy)]
pub struct SyncedUntil {
    pub day: NaiveDate,
    /// Whether it's certain that nothing from before is missing. Without that, `day` is
    /// the day of the latest transaction.
    pub complete: bool,
}

/// DuckDB repository implementation
///
/// Uses per-operation filesystem locking for safe multi-process access.
/// Each operation acquires an exclusive lock, opens a connection, performs work,
/// checkpoints (for writes), closes the connection, and releases the lock.
/// This allows the CLI to work while the desktop app is idle.
pub struct DuckDbRepository {
    db_path: PathBuf,
    encryption_key: Option<String>,
}

impl DuckDbRepository {
    /// Create a new DuckDB repository
    ///
    /// For encrypted databases, uses DuckDB's ATTACH with ENCRYPTION_KEY.
    /// The key should be the hex-encoded derived key from Argon2.
    ///
    /// Uses per-operation filesystem locking to allow multiple processes
    /// (app, CLI) to safely share the database, with access serialized.
    pub fn new(db_path: &Path, encryption_key: Option<&str>) -> Result<Self> {
        // Ensure parent directory exists
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let repo = Self {
            db_path: db_path.to_path_buf(),
            encryption_key: encryption_key.map(|k| k.to_string()),
        };

        // Verify we can open the database (acquires and releases lock)
        repo.with_connection(|_| Ok(()))?;

        Ok(repo)
    }

    /// Get the encryption key (if any) used by this repository
    pub fn encryption_key(&self) -> Option<&str> {
        self.encryption_key.as_deref()
    }

    /// Acquire the filesystem lock for database access. See [`lock_database`].
    fn acquire_lock(&self) -> Result<File> {
        lock_database(&self.db_path)
    }

    /// Execute a read-only operation with the database connection.
    ///
    /// Acquires the filesystem lock, opens a connection, runs the closure,
    /// closes the connection, and releases the lock.
    fn with_connection<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        // Acquire filesystem lock (released when _lock drops)
        let _lock = self.acquire_lock()?;

        // Open connection (closed when conn drops)
        let conn = Self::try_open_connection(&self.db_path, self.encryption_key.as_deref())?;

        // Execute the operation
        f(&conn)
        // conn drops here (connection closed)
        // _lock drops here (lock released)
    }

    /// Execute a write operation with the database connection.
    ///
    /// Same as with_connection but also checkpoints after the operation
    /// to flush WAL to the main database file.
    fn with_connection_write<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        // Acquire filesystem lock (released when _lock drops)
        let _lock = self.acquire_lock()?;

        // Open connection
        let key = self.encryption_key.as_deref();
        Self::finish_last_changes(&self.db_path, key)?;
        Self::prepare_undo(&self.db_path, key);
        let conn = Self::connect(&self.db_path, key, false)?;

        // Execute the operation
        let result = f(&conn)?;

        Self::finish_saving(&self.db_path, conn);

        Ok(result)
        // _lock drops here (lock released)
    }

    /// Execute a read-only operation with a DuckDB read-only connection.
    ///
    /// Unlike `with_connection`, this opens the database in READ_ONLY mode,
    /// preventing any write operations at the database engine level.
    fn with_readonly_connection<T, F>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&Connection) -> Result<T>,
    {
        let _lock = self.acquire_lock()?;
        let key = self.encryption_key.as_deref();
        Self::drop_damaged_changes(&self.db_path, key)?;
        let conn = Self::connect(&self.db_path, key, true)?;
        f(&conn)
    }

    /// Open a connection that can make changes.
    fn try_open_connection(db_path: &Path, encryption_key: Option<&str>) -> Result<Connection> {
        Self::finish_last_changes(db_path, encryption_key)?;
        Self::connect(db_path, encryption_key, false)
    }

    /// If the last changes were saved, but aren't in the database file itself yet
    fn finish_last_changes(db_path: &Path, encryption_key: Option<&str>) -> Result<()> {
        drop_unfinished_file(db_path);
        Self::drop_damaged_changes(db_path, encryption_key)?;
        if has_unfinished_changes(db_path) {
            Self::prepare_undo(db_path, encryption_key);
            let conn = Self::connect(db_path, encryption_key, false)?;
            conn.execute_batch("CHECKPOINT")
                .context("Couldn't finish saving the last changes")?;
            Self::finish_saving(db_path, conn);
        }
        Ok(())
    }

    /// If the power went off while changes were being saved, a part of them can be missing.
    /// DuckDB only expects that of the end, and otherwise it doesn't open the database at
    /// all. Those changes were never complete, so what was there before them is right.
    ///
    /// Tried with a copy: on Windows, DuckDB keeps a file open after failing to open it.
    /// Then the copy can't be removed yet either, so the next save does that.
    fn drop_damaged_changes(db_path: &Path, encryption_key: Option<&str>) -> Result<()> {
        if !has_unfinished_changes(db_path) {
            return Ok(());
        }
        let trial = trial_path(db_path);
        let _ = std::fs::remove_dir_all(&trial);
        let opened = std::fs::create_dir(&trial)
            .map_err(anyhow::Error::from)
            .and_then(|_| copy_with_changes(db_path, &trial))
            .and_then(|copy| Self::connect(&copy, encryption_key, true).map(drop));
        let _ = std::fs::remove_dir_all(&trial);
        // If there's no copy, the disk is full, maybe. Usually nothing is damaged.
        if let Err(e) = opened {
            let e = e.to_string();
            // The second one is how that looks with a password.
            let damaged = e.contains("Corrupt WAL file") || e.contains("AES tag");
            if e.contains("Failure while replaying WAL file") && damaged {
                std::fs::remove_file(wal_path(db_path))?;
            }
        }
        Ok(())
    }

    /// Put what was changed in the database file itself, and close it. That happens only
    /// once per connection: after that, [`undo`] needs a new copy, for the next save.
    fn finish_saving(db_path: &Path, conn: Connection) {
        let _ = conn.execute("CHECKPOINT", []);
        let blocks = undo::blocks(&conn);
        drop(conn);
        let _ = std::fs::remove_dir_all(trial_path(db_path));
        if let (Ok(blocks), false) = (blocks, undo::is_current(db_path)) {
            // Saving also works without, it just can't be undone.
            let _ = undo::keep(db_path, &blocks);
        }
    }

    /// Usually the last save did this. But that could have been an older version, or it
    /// was stopped right after saving. The database has to be closed.
    fn prepare_undo(db_path: &Path, encryption_key: Option<&str>) {
        if undo::is_current(db_path) {
            return;
        }
        let blocks = Self::connect(db_path, encryption_key, true).and_then(|c| undo::blocks(&c));
        if let Ok(blocks) = blocks {
            let _ = undo::keep(db_path, &blocks);
        }
    }

    /// Open a database connection.
    ///
    /// When `read_only` is true, opens the database in DuckDB's READ_ONLY mode,
    /// which prevents any write operations at the database engine level.
    fn connect(
        db_path: &Path,
        encryption_key: Option<&str>,
        read_only: bool,
    ) -> Result<Connection> {
        CONNECTIONS_OPENED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if cfg!(windows) {
            check_key(db_path, encryption_key)?;
        }
        // IMPORTANT: Disable extension autoloading to avoid macOS code signing issues
        // (cached extensions in ~/.duckdb/extensions may have different Team IDs)
        //
        // An encrypted database has to be attached to one in memory. One that has changes
        // next to it too: opening it directly fails if a table was altered (DuckDB 1.4.5:
        // "GetDefaultDatabase with no default database set").
        let conn = if encryption_key.is_some() || has_unfinished_changes(db_path) {
            let conn = Connection::open_in_memory_with_flags(base_config()?)?;
            if encryption_key.is_some() {
                // Ensure OpenSSL crypto module is available for encrypted database access
                ensure_encryption_support(&conn)?;
            }
            attach(&conn, db_path, "main_db", encryption_key, read_only)?;
            conn.execute_batch("USE main_db")?;
            conn
        } else {
            let mut config = base_config()?;
            if read_only {
                config = config.access_mode(duckdb::AccessMode::ReadOnly)?;
            }
            Connection::open_with_flags(db_path, config)?
        };

        // Note: JSON extension is statically linked via Cargo feature "json"
        // No LOAD required - it's compiled into DuckDB
        // ICU is NOT included - all date functions use Rust-computed dates

        if read_only {
            // Read-only connections serve untrusted callers (the MCP `query`
            // tool, `tl query` without --allow-writes). DuckDB's read-only
            // mode protects the *database* but not the *host*: `read_text`,
            // `read_csv`, `COPY ... TO`, `ATTACH`, `INSTALL`/`LOAD` still reach
            // the filesystem, which would let a read-scoped query exfiltrate
            // the hub token or write files. Disabling external access closes
            // that. It must be set AFTER the encrypted ATTACH above (which
            // needs filesystem access), and it's a one-way latch — DuckDB
            // refuses to re-enable it at runtime — so a later `SET` in a
            // malicious query can't undo it. The statement-level read-only
            // gate is the other half; this stops the reads that gate can't
            // (file access lives inside otherwise-valid SELECTs).
            conn.execute("SET enable_external_access = false", [])?;
        }

        Ok(conn)
    }

    /// Run database migrations using the MigrationService
    ///
    /// Returns the migration result showing what was applied.
    pub fn run_migrations(&self) -> Result<crate::services::MigrationResult> {
        self.with_connection_write(|conn| {
            let migration_service = MigrationService::new(conn);
            migration_service.run_pending()
        })
    }

    /// Ensure database schema exists (runs pending migrations)
    pub fn ensure_schema(&self) -> Result<()> {
        if !self.set_up_new()? {
            self.run_migrations()?;
        }
        Ok(())
    }

    /// The same when Treeline starts, with the currency from Settings.
    pub fn ensure_schema_with(&self, currency: &str) -> Result<()> {
        self.set_up_new()?;
        self.with_connection_write(|conn| {
            let migration_service = MigrationService::new(conn);
            migration_service.run_pending()?;
            migration_service.use_currency_from_settings(currency)
        })
    }

    /// Set up a new database next to where it goes, and put it there when it's complete.
    /// Some migrations can't be repeated if only a part of them was done.
    /// Returns false if it isn't new.
    fn set_up_new(&self) -> Result<bool> {
        if !is_new(&self.db_path) {
            return Ok(false);
        }
        let _lock = self.acquire_lock()?;
        if !is_new(&self.db_path) {
            return Ok(false);
        }
        self.write_next_to_it(|new| {
            let conn = Self::connect(new, self.encryption_key.as_deref(), false)?;
            MigrationService::new(&conn).run_pending()?;
            Ok(conn.execute_batch("CHECKPOINT")?)
        })?;
        Ok(true)
    }

    /// Write another database file next to this one, which then replaces it in one step.
    /// The caller holds the lock.
    fn write_next_to_it(&self, write: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
        let new = self.db_path.with_extension("duckdb.tmp");
        let changes = self.db_path.with_extension("duckdb.tmp.wal");
        let remove_new = || {
            let _ = std::fs::remove_file(&new);
            let _ = std::fs::remove_file(&changes);
        };
        remove_new(); // From a run that was stopped
        let written = write(&new).and_then(|_| {
            // It all has to be in that file itself.
            anyhow::ensure!(
                !changes.exists(),
                "The new database couldn't be finished. Nothing was changed."
            );
            drop_unfinished_changes(&self.db_path)?;
            Ok(std::fs::rename(&new, &self.db_path)?)
        });
        if written.is_err() {
            remove_new();
        }
        written
    }

    /// Force a checkpoint to flush WAL to the main database file.
    ///
    /// This should be called before any operation that reads the raw database file
    /// (like backups) to ensure data consistency. Without this, data in the WAL
    /// file may not be included in the backup.
    pub fn checkpoint(&self) -> Result<()> {
        self.with_connection_write(|conn| {
            conn.execute_batch("CHECKPOINT")?;
            Ok(())
        })
    }

    /// Get the path to the database file
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    // === Account operations ===

    pub fn get_accounts(&self) -> Result<Vec<Account>> {
        self.with_connection(|conn| {
            let mut stmt =
                conn.prepare(&format!("SELECT {ACCOUNT_COLUMNS} FROM sys_accounts a"))?;

            let accounts = stmt
                .query_map([], |row| Self::row_to_account(row))?
                .collect::<duckdb::Result<_>>()?;

            Ok(accounts)
        })
    }

    pub fn get_account_by_id(&self, id: &str) -> Result<Option<Account>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {ACCOUNT_COLUMNS} FROM sys_accounts a WHERE a.account_id = ?"
            ))?;

            let account = stmt.query_row([id], |row| Self::row_to_account(row)).ok();

            Ok(account)
        })
    }

    fn row_to_account(row: &duckdb::Row) -> std::result::Result<Account, duckdb::Error> {
        // Note: column 5 (external_ids) is read but not used - kept for backwards compat
        let created_str: String = row.get(9).unwrap_or_default();
        let updated_str: String = row.get(10).unwrap_or_default();
        let sf_extra_json: Option<String> = row.get(23).ok();

        Ok(Account {
            id: row.get(0)?,
            name: row.get(1).unwrap_or_default(),
            nickname: row.get(2).ok(),
            account_type: row.get::<_, Option<String>>(3).ok().flatten(),
            classification: row.get::<_, Option<String>>(12).ok().flatten(),
            currency: row.get(4).unwrap_or_else(|_| "USD".to_string()),
            institution_name: row.get(6).ok(),
            institution_url: row.get(7).ok(),
            institution_domain: row.get(8).ok(),
            created_at: parse_timestamp(&created_str),
            updated_at: parse_timestamp(&updated_str),
            // Balance from latest balance snapshot (column 11)
            balance: row
                .get::<_, Option<f64>>(11)
                .ok()
                .flatten()
                .map(|f| Decimal::try_from(f).unwrap_or_default()),
            // Manual flag (column 13)
            is_manual: row
                .get::<_, Option<bool>>(13)
                .ok()
                .flatten()
                .unwrap_or(false),
            // SimpleFIN fields (columns 14-23)
            sf_id: row.get(14).ok(),
            sf_name: row.get(15).ok(),
            sf_currency: row.get(16).ok(),
            sf_balance: row.get(17).ok(),
            sf_available_balance: row.get(18).ok(),
            sf_balance_date: row.get(19).ok(),
            sf_org_name: row.get(20).ok(),
            sf_org_url: row.get(21).ok(),
            sf_org_domain: row.get(22).ok(),
            sf_extra: sf_extra_json.and_then(|s| serde_json::from_str(&s).ok()),
            // Lunchflow fields (columns 24-30)
            lf_id: row.get(24).ok(),
            lf_name: row.get(25).ok(),
            lf_institution_name: row.get(26).ok(),
            lf_institution_logo: row.get(27).ok(),
            lf_provider: row.get(28).ok(),
            lf_currency: row.get(29).ok(),
            lf_status: row.get(30).ok(),
        })
    }

    pub fn upsert_account(&self, account: &Account) -> Result<()> {
        self.with_connection_write(|conn| Self::upsert_account_on(conn, account))
    }

    /// Add an account together with a balance.
    pub fn create_account(
        &self,
        account: &Account,
        balance: Option<&BalanceSnapshot>,
    ) -> Result<()> {
        self.with_connection_write(|conn| {
            // Rolled back when it's dropped before the commit
            let conn = conn.unchecked_transaction()?;
            Self::upsert_account_on(&conn, account)?;
            if let Some(balance) = balance {
                insert_balance_snapshot(&conn, balance)?;
            }
            conn.commit()?;
            Ok(())
        })
    }

    pub fn edit_account(&self, id: &str, fields: &AccountFields) -> Result<()> {
        self.with_connection_write(|conn| {
            let changed = conn.execute(
                "UPDATE sys_accounts SET name = ?, nickname = ?, institution_name = ?,
                        account_type = ?, classification = ?, currency = coalesce(?, currency),
                        updated_at = ?
                 WHERE account_id = ?",
                params![
                    fields.name,
                    fields.nickname,
                    fields.institution_name,
                    fields.account_type,
                    fields.classification,
                    fields.currency,
                    Utc::now().to_rfc3339(),
                    id,
                ],
            )?;
            anyhow::ensure!(changed == 1, "This account doesn't exist anymore");
            Ok(())
        })
    }

    /// Upsert many accounts over one connection and one checkpoint.
    ///
    /// Sync used to call `upsert_account` per account, and every call opens
    /// a fresh DuckDB instance (re-attaching and re-decrypting an encrypted
    /// file) and checkpoints. On a small hub VM that cost seconds per account.
    /// Statements still auto-commit one by one, exactly as before.
    pub fn bulk_upsert_accounts(&self, accounts: &[Account]) -> Result<()> {
        if accounts.is_empty() {
            return Ok(());
        }
        self.with_connection_write(|conn| {
            for account in accounts {
                Self::upsert_account_on(conn, account)?;
            }
            Ok(())
        })
    }

    fn upsert_account_on(conn: &Connection, account: &Account) -> Result<()> {
        // Write empty JSON for external_ids - kept for backwards compat with DB schema
        let external_ids = "{}";
        let sf_extra = account.sf_extra.as_ref().map(|v| v.to_string());

        // Use COALESCE to preserve user-edited values like Python CLI does
        // Note: balance is stored in balance_snapshots, not in accounts table (matching Python schema)
        // Classification is preserved on sync - we only set it if the user hasn't already set one
        conn.execute(
            "INSERT INTO sys_accounts (account_id, name, nickname, account_type, classification, currency,
                                       external_ids, institution_name, institution_url, institution_domain,
                                       created_at, updated_at, is_manual,
                                       sf_id, sf_name, sf_currency, sf_balance, sf_available_balance,
                                       sf_balance_date, sf_org_name, sf_org_url, sf_org_domain, sf_extra,
                                       lf_id, lf_name, lf_institution_name, lf_institution_logo,
                                       lf_provider, lf_currency, lf_status)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (account_id) DO UPDATE SET
                name = EXCLUDED.name,
                nickname = COALESCE(sys_accounts.nickname, EXCLUDED.nickname),
                account_type = COALESCE(sys_accounts.account_type, EXCLUDED.account_type),
                classification = COALESCE(sys_accounts.classification, EXCLUDED.classification),
                -- Not if the bank didn't say. Then it's only a guess.
                currency = CASE WHEN coalesce(EXCLUDED.sf_currency, EXCLUDED.lf_currency) IS NULL
                                THEN sys_accounts.currency ELSE EXCLUDED.currency END,
                external_ids = EXCLUDED.external_ids,
                institution_name = COALESCE(EXCLUDED.institution_name, sys_accounts.institution_name),
                institution_url = COALESCE(EXCLUDED.institution_url, sys_accounts.institution_url),
                institution_domain = COALESCE(EXCLUDED.institution_domain, sys_accounts.institution_domain),
                updated_at = EXCLUDED.updated_at,
                is_manual = COALESCE(sys_accounts.is_manual, EXCLUDED.is_manual),
                sf_id = COALESCE(EXCLUDED.sf_id, sys_accounts.sf_id),
                sf_name = COALESCE(EXCLUDED.sf_name, sys_accounts.sf_name),
                sf_currency = COALESCE(EXCLUDED.sf_currency, sys_accounts.sf_currency),
                sf_balance = COALESCE(EXCLUDED.sf_balance, sys_accounts.sf_balance),
                sf_available_balance = COALESCE(EXCLUDED.sf_available_balance, sys_accounts.sf_available_balance),
                sf_balance_date = COALESCE(EXCLUDED.sf_balance_date, sys_accounts.sf_balance_date),
                sf_org_name = COALESCE(EXCLUDED.sf_org_name, sys_accounts.sf_org_name),
                sf_org_url = COALESCE(EXCLUDED.sf_org_url, sys_accounts.sf_org_url),
                sf_org_domain = COALESCE(EXCLUDED.sf_org_domain, sys_accounts.sf_org_domain),
                sf_extra = COALESCE(EXCLUDED.sf_extra, sys_accounts.sf_extra),
                lf_id = COALESCE(EXCLUDED.lf_id, sys_accounts.lf_id),
                lf_name = COALESCE(EXCLUDED.lf_name, sys_accounts.lf_name),
                lf_institution_name = COALESCE(EXCLUDED.lf_institution_name, sys_accounts.lf_institution_name),
                lf_institution_logo = COALESCE(EXCLUDED.lf_institution_logo, sys_accounts.lf_institution_logo),
                lf_provider = COALESCE(EXCLUDED.lf_provider, sys_accounts.lf_provider),
                lf_currency = COALESCE(EXCLUDED.lf_currency, sys_accounts.lf_currency),
                lf_status = COALESCE(EXCLUDED.lf_status, sys_accounts.lf_status)",
            params![
                account.id.to_string(),
                account.name,
                account.nickname,
                account.account_type.as_ref().map(|t| t.to_string()),
                account.classification.as_ref().map(|c| c.to_string()),
                account.currency,
                external_ids,
                account.institution_name,
                account.institution_url,
                account.institution_domain,
                account.created_at.to_rfc3339(),
                account.updated_at.to_rfc3339(),
                account.is_manual,
                account.sf_id,
                account.sf_name,
                account.sf_currency,
                account.sf_balance,
                account.sf_available_balance,
                account.sf_balance_date,
                account.sf_org_name,
                account.sf_org_url,
                account.sf_org_domain,
                sf_extra,
                account.lf_id,
                account.lf_name,
                account.lf_institution_name,
                account.lf_institution_logo,
                account.lf_provider,
                account.lf_currency,
                account.lf_status,
            ],
        )?;

        Ok(())
    }

    /// Delete an account and all associated data (transactions, balance snapshots)
    ///
    /// Note: We intentionally don't wrap this in an explicit transaction because
    /// DuckDB validates foreign key constraints at statement-level, not at commit
    /// time. Within a transaction, the DELETE from sys_accounts fails FK validation
    /// because it doesn't "see" the earlier deletes of child records.
    ///
    /// Data consistency is maintained by:
    /// 1. Filesystem lock preventing concurrent access
    /// 2. Delete order respecting FK constraints (children before parent)
    /// 3. Each statement auto-committing on success
    /// 4. Forgetting first how far the bank was synced. If this is stopped halfway, the
    ///    account is still there, and the next sync brings all of it back.
    pub fn delete_account(&self, account_id: &str) -> Result<()> {
        self.with_connection_write(|conn| {
            // 1. If the bank still has it, the next sync starts over
            conn.execute(
                "DELETE FROM sys_account_syncs WHERE account_id = ?",
                params![account_id],
            )?;

            // Transactions and snapshots reference accounts, so delete them before it

            // 2. Delete all transactions (including soft-deleted ones)
            conn.execute(
                "DELETE FROM sys_transactions WHERE account_id = ?",
                params![account_id],
            )?;

            // 3. Delete all balance snapshots
            conn.execute(
                "DELETE FROM sys_balance_snapshots WHERE account_id = ?",
                params![account_id],
            )?;

            // 4. Delete what was invested
            conn.execute(
                "DELETE FROM sys_holding_snapshots WHERE account_id = ?",
                params![account_id],
            )?;

            // 5. Delete the account
            conn.execute(
                "DELETE FROM sys_accounts WHERE account_id = ?",
                params![account_id],
            )?;

            Ok(())
        })
    }

    // === Transaction operations ===

    pub fn get_transactions(&self) -> Result<Vec<Transaction>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {TRANSACTION_COLUMNS} FROM sys_transactions WHERE deleted_at IS NULL"
            ))?;

            let transactions = stmt
                .query_map([], |row| Self::row_to_transaction(row))?
                .collect::<duckdb::Result<_>>()?;

            Ok(transactions)
        })
    }

    /// Get transactions for a specific account, ordered by transaction_date DESC
    pub fn get_transactions_by_account(&self, account_id: &str) -> Result<Vec<Transaction>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {TRANSACTION_COLUMNS} FROM sys_transactions
                 WHERE account_id = ? AND deleted_at IS NULL
                 ORDER BY transaction_date DESC"
            ))?;

            let transactions = stmt
                .query_map([account_id], |row| Self::row_to_transaction(row))?
                .collect::<duckdb::Result<_>>()?;

            Ok(transactions)
        })
    }

    pub fn get_transaction_count(&self) -> Result<i64> {
        self.with_connection(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sys_transactions WHERE deleted_at IS NULL",
                [],
                |row| row.get(0),
            )?;
            Ok(count)
        })
    }

    /// Up to which day each account has something from this provider. Accounts that never
    /// got anything aren't in here.
    pub fn synced_until(
        &self,
        provider: &str,
    ) -> Result<std::collections::HashMap<String, SyncedUntil>> {
        let from_bank = match provider {
            "simplefin" => "sf_id",
            "lunchflow" => "lf_id",
            _ => "transaction_id",
        };
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT account_id, last_synced_at::DATE::VARCHAR, true FROM sys_account_syncs
                 UNION ALL
                 SELECT account_id, max(posted_date)::VARCHAR, false FROM sys_transactions
                 WHERE {from_bank} IS NOT NULL
                   AND account_id NOT IN (SELECT account_id FROM sys_account_syncs)
                 GROUP BY account_id"
            ))?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get(0)?, row.get::<_, String>(1)?, row.get(2)?))
            })?;
            rows.map(|row| {
                let (account, day, complete) = row?;
                let day = day.parse()?;
                Ok((account, SyncedUntil { day, complete }))
            })
            .collect()
        })
    }

    /// Remember that these accounts have everything from their bank up to some moment.
    pub fn set_synced_until(&self, accounts: &[(String, DateTime<Utc>)]) -> Result<()> {
        if accounts.is_empty() {
            return Ok(());
        }
        self.with_connection_write(|conn| {
            for (id, at) in accounts {
                let at = at.naive_utc().format("%Y-%m-%d %H:%M:%S").to_string();
                // `created_at` is given, because the table may have no default for it: if a
                // device with an older version got it in a merge, it made it without one.
                conn.execute(
                    "INSERT INTO sys_account_syncs (account_id, last_synced_at, created_at)
                     VALUES (?, CAST(? AS TIMESTAMP), now()::TIMESTAMP)
                     ON CONFLICT DO UPDATE SET
                         last_synced_at = greatest(last_synced_at, excluded.last_synced_at)",
                    params![id, at],
                )?;
            }
            Ok(())
        })
    }

    /// Save one account's holdings for `as_of`, replacing any snapshot already
    /// stored for that day, then apply retention for the account: snapshots
    /// on or after `keep_daily_from` are kept, older ones only if they are the
    /// account's latest snapshot in their calendar month. One transaction.
    ///
    /// Positions sharing a security key (e.g. tax lots) are merged. A position
    /// that gains a CUSIP/ISIN/ticker keeps the `name:` key it had before in
    /// this account, so its history doesn't split. Positions are stored sorted
    /// by key, so identical holdings compare equal across databases.
    /// Returns the number of positions stored.
    pub fn save_holdings_snapshot(
        &self,
        account_id: &str,
        as_of: NaiveDate,
        snapshot: &HoldingsSnapshot,
        source: &str,
        keep_daily_from: NaiveDate,
    ) -> Result<usize> {
        const POSITIONS_TYPE: &str = r#"[{"security_key":"VARCHAR","name":"VARCHAR","ticker":"VARCHAR","cusip":"VARCHAR","isin":"VARCHAR","figi":"VARCHAR","quantity":"DECIMAL(24,8)","price":"DECIMAL(24,8)","value":"DECIMAL(18,2)","cost_basis":"DECIMAL(18,2)","currency":"VARCHAR"}]"#;
        let account = account_id.to_string();
        let day = as_of.format("%Y-%m-%d").to_string();
        let cutoff = keep_daily_from.format("%Y-%m-%d").to_string();
        self.with_connection_write(|conn| {
            let name_keys: std::collections::HashSet<String> = {
                let mut stmt = conn.prepare(
                    "SELECT DISTINCT p.security_key
                     FROM sys_holding_snapshots s, unnest(s.positions) AS u(p)
                     WHERE s.account_id = ? AND p.security_key LIKE 'name:%'",
                )?;
                let rows = stmt.query_map(params![account], |r| r.get::<_, String>(0))?;
                rows.collect::<duckdb::Result<_>>()?
            };

            let mut merged: std::collections::BTreeMap<String, Holding> =
                std::collections::BTreeMap::new();
            for h in &snapshot.holdings {
                let mut key = h.security_key();
                if !key.starts_with("name:") {
                    if let Some(nk) = h.name_key() {
                        if name_keys.contains(&nk) {
                            key = nk;
                        }
                    }
                }
                match merged.get_mut(&key) {
                    None => {
                        merged.insert(key, h.clone());
                    }
                    Some(m) => {
                        let add = |a: Option<Decimal>, b: Option<Decimal>| match (a, b) {
                            (Some(x), Some(y)) => Some(x + y),
                            _ => None,
                        };
                        m.quantity = add(m.quantity, h.quantity);
                        m.value = add(m.value, h.value);
                        m.cost_basis = add(m.cost_basis, h.cost_basis);
                    }
                }
            }
            let dec = |d: Option<Decimal>| d.map(|x| x.to_string());
            let positions: Vec<serde_json::Value> = merged
                .iter()
                .map(|(key, h)| {
                    serde_json::json!({
                        "security_key": key,
                        "name": h.name,
                        "ticker": h.ticker,
                        "cusip": h.cusip,
                        "isin": h.isin,
                        "figi": h.figi,
                        "quantity": dec(h.quantity),
                        "price": dec(h.price),
                        "value": dec(h.value),
                        "cost_basis": dec(h.cost_basis),
                        "currency": h.currency,
                    })
                })
                .collect();
            let positions_json = serde_json::to_string(&positions)?;

            conn.execute_batch("BEGIN TRANSACTION")?;
            let outcome = (|| -> Result<usize> {
                conn.execute(
                    "DELETE FROM sys_holding_snapshots WHERE account_id = ? AND as_of = CAST(? AS DATE)",
                    params![account, day],
                )?;
                conn.execute(
                    "INSERT INTO sys_holding_snapshots
                        (account_id, as_of, total_value, position_count, currency, source, positions)
                     VALUES (?, CAST(? AS DATE), CAST(? AS DECIMAL(18,2)), ?, ?, ?, from_json(?, ?))",
                    params![
                        account,
                        day,
                        dec(snapshot.total_value),
                        positions.len() as i64,
                        snapshot.currency,
                        source,
                        positions_json,
                        POSITIONS_TYPE
                    ],
                )?;
                conn.execute(
                    "DELETE FROM sys_holding_snapshots s
                     WHERE s.account_id = ? AND s.as_of < CAST(? AS DATE)
                       AND s.as_of < (SELECT max(t.as_of) FROM sys_holding_snapshots t
                                      WHERE t.account_id = s.account_id
                                        AND date_trunc('month', t.as_of) = date_trunc('month', s.as_of))",
                    params![account, cutoff],
                )?;
                Ok(positions.len())
            })();
            match outcome {
                Ok(n) => {
                    conn.execute_batch("COMMIT")?;
                    Ok(n)
                }
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    Err(e)
                }
            }
        })
    }

    /// Latest holdings snapshot per account: account_id -> (as_of, positions).
    pub fn get_latest_holdings_by_account(&self) -> Result<HashMap<String, (String, i64)>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT account_id, strftime(max(as_of), '%Y-%m-%d'),
                        arg_max(position_count, as_of)
                 FROM sys_holding_snapshots GROUP BY account_id",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        (r.get::<_, String>(1)?, r.get::<_, i64>(2)?),
                    ))
                })?
                .collect::<duckdb::Result<_>>()?;
            Ok(rows)
        })
    }

    /// Securities in each account's latest holdings snapshot:
    /// (account_id, security_key, name, ticker, cusip, value).
    pub fn get_latest_positions(
        &self,
    ) -> Result<
        Vec<(
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<Decimal>,
            String,
        )>,
    > {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT account_id, security_key, name, ticker, cusip, value::VARCHAR,
                        coalesce(currency, 'USD')
                 FROM holdings ORDER BY account_id, security_key",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?.and_then(|v| v.parse().ok()),
                        r.get::<_, String>(6)?,
                    ))
                })?
                .collect::<duckdb::Result<_>>()?;
            Ok(rows)
        })
    }

    /// Stored allocation snapshots: (security_key, as_of, name, breakdown,
    /// source), oldest first per security.
    #[allow(clippy::type_complexity)]
    pub fn get_allocation_snapshots(
        &self,
    ) -> Result<
        Vec<(
            String,
            String,
            Option<String>,
            Vec<AllocationPart>,
            Option<String>,
        )>,
    > {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT security_key, strftime(as_of, '%Y-%m-%d'), name,
                        to_json(list_transform(breakdown, b -> {
                            'asset_class': b.asset_class,
                            'region': b.region,
                            'weight': b.weight::VARCHAR
                        }))::VARCHAR,
                        source
                 FROM sys_allocation_snapshots ORDER BY security_key, as_of",
            )?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                    ))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            rows.into_iter()
                .map(|(k, d, n, b, s)| {
                    #[derive(serde::Deserialize)]
                    struct Raw {
                        asset_class: String,
                        region: Option<String>,
                        weight: String,
                    }
                    let raw: Vec<Raw> = serde_json::from_str(&b)?;
                    let parts = raw
                        .into_iter()
                        .map(|r| {
                            Ok(AllocationPart {
                                asset_class: r.asset_class,
                                region: r.region,
                                weight: r.weight.parse()?,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?;
                    Ok((k, d, n, parts, s))
                })
                .collect()
        })
    }

    /// Save one breakdown, dated `as_of`, for each security, replacing any
    /// breakdown of the same security and date. Weights are fractions summing
    /// to 1. One transaction.
    pub fn save_allocation_snapshots(
        &self,
        securities: &[(String, Option<String>)],
        as_of: NaiveDate,
        breakdown: &[AllocationPart],
        source: Option<&str>,
    ) -> Result<()> {
        const BREAKDOWN_TYPE: &str =
            r#"[{"asset_class":"VARCHAR","region":"VARCHAR","weight":"DECIMAL(7,6)"}]"#;
        let mut sorted = breakdown.to_vec();
        sorted.sort_by(|a, b| (&a.asset_class, &a.region).cmp(&(&b.asset_class, &b.region)));
        let json = serde_json::to_string(
            &sorted
                .iter()
                .map(|p| {
                    serde_json::json!({
                        "asset_class": p.asset_class,
                        "region": p.region,
                        "weight": p.weight.to_string()
                    })
                })
                .collect::<Vec<_>>(),
        )?;
        let day = as_of.format("%Y-%m-%d").to_string();
        self.with_connection_write(|conn| {
            conn.execute_batch("BEGIN TRANSACTION")?;
            let outcome = (|| -> Result<()> {
                for (key, name) in securities {
                    conn.execute(
                        "DELETE FROM sys_allocation_snapshots WHERE security_key = ? AND as_of = CAST(? AS DATE)",
                        params![key, day],
                    )?;
                    conn.execute(
                        "INSERT INTO sys_allocation_snapshots (security_key, as_of, name, breakdown, source)
                         VALUES (?, CAST(? AS DATE), ?, from_json(?, ?), ?)",
                        params![key, day, name, json, BREAKDOWN_TYPE, source],
                    )?;
                }
                Ok(())
            })();
            match outcome {
                Ok(()) => {
                    conn.execute_batch("COMMIT")?;
                    Ok(())
                }
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    Err(e)
                }
            }
        })
    }

    /// Delete every allocation snapshot of these securities. Returns rows deleted.
    pub fn delete_allocation_snapshots(&self, keys: &[String]) -> Result<usize> {
        self.with_connection_write(|conn| {
            let mut n = 0;
            for key in keys {
                n += conn.execute(
                    "DELETE FROM sys_allocation_snapshots WHERE security_key = ?",
                    params![key],
                )?;
            }
            Ok(n)
        })
    }

    pub fn get_balance_snapshot_count(&self) -> Result<i64> {
        self.with_connection(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM sys_balance_snapshots", [], |row| {
                    row.get(0)
                })?;
            Ok(count)
        })
    }

    pub fn get_transaction_date_range(&self) -> Result<crate::services::DateRange> {
        self.with_connection(|conn| {
            let result: (Option<String>, Option<String>) = conn.query_row(
                "SELECT
                    MIN(transaction_date)::VARCHAR,
                    MAX(transaction_date)::VARCHAR
                 FROM sys_transactions
                 WHERE deleted_at IS NULL",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok(crate::services::DateRange {
                earliest: result.0,
                latest: result.1,
            })
        })
    }

    fn row_to_transaction(row: &duckdb::Row) -> std::result::Result<Transaction, duckdb::Error> {
        let amount = read_decimal(row, 2)?;
        let tx_date_str: String = row.get(5).unwrap_or_default();
        let posted_date_str: String = row.get(6).unwrap_or_default();

        let tags = read_tags(row, 7)?;

        // Note: column 8 (external_ids) is in the query but not used - kept for backwards compat
        let created_str: String = row.get(11).unwrap_or_default();
        let updated_str: String = row.get(12).unwrap_or_default();
        let sf_extra_json: Option<String> = row.get(23).ok();
        let lf_date_str: Option<String> = row.get(28).ok();

        Ok(Transaction {
            id: row.get(0)?,
            account_id: row.get(1)?,
            amount,
            description: row.get(3).ok(),
            notes: row.get(4).ok(),
            transaction_date: parse_date(&tx_date_str),
            posted_date: parse_date(&posted_date_str),
            tags,
            deleted_at: None,
            parent_transaction_id: row.get(10).ok(),
            created_at: parse_timestamp(&created_str),
            updated_at: parse_timestamp(&updated_str),
            // CSV Import tracking (columns 13-14)
            csv_fingerprint: row.get(13).ok(),
            csv_batch_id: row.get(14).ok(),
            // Manual flag (column 15)
            is_manual: row
                .get::<_, Option<bool>>(15)
                .ok()
                .flatten()
                .unwrap_or(false),
            // Auto-tag tracking (column 16)
            tags_auto_applied: row
                .get::<_, Option<bool>>(16)
                .ok()
                .flatten()
                .unwrap_or(false),
            // SimpleFIN fields (columns 17-23)
            sf_id: row.get(17).ok(),
            sf_posted: row.get(18).ok(),
            sf_amount: row.get(19).ok(),
            sf_description: row.get(20).ok(),
            sf_transacted_at: row.get(21).ok(),
            sf_pending: row.get(22).ok(),
            sf_extra: sf_extra_json.and_then(|s| serde_json::from_str(&s).ok()),
            // Lunchflow fields (columns 24-31)
            lf_id: row.get(24).ok(),
            lf_account_id: row.get(25).ok(),
            lf_amount: read_decimal(row, 26).ok(),
            lf_currency: row.get(27).ok(),
            lf_date: lf_date_str.map(|s| parse_date(&s)),
            lf_merchant: row.get(29).ok(),
            lf_description: row.get(30).ok(),
            lf_is_pending: row.get(31).ok(),
        })
    }

    pub fn upsert_transaction(&self, tx: &Transaction) -> Result<()> {
        self.with_connection_write(|conn| {
            // Write empty JSON for external_ids - kept for backwards compat with DB schema
            let external_ids = "{}";
            let sf_extra = tx.sf_extra.as_ref().map(|v| v.to_string());

            // Build tags array literal for DuckDB: ['tag1', 'tag2']
            let tags_literal = format_tags_array(&tx.tags);

            // Use raw SQL with array literal since DuckDB Rust binding doesn't support array params well
            let sql = format!(
                "INSERT INTO sys_transactions (transaction_id, account_id, amount, description, notes,
                                               transaction_date, posted_date, tags, external_ids,
                                               parent_transaction_id, created_at, updated_at,
                                               csv_fingerprint, csv_batch_id, is_manual, tags_auto_applied,
                                               sf_id, sf_posted, sf_amount, sf_description, sf_transacted_at, sf_pending, sf_extra,
                                               lf_id, lf_account_id, lf_amount, lf_currency, lf_date, lf_merchant, lf_description, lf_is_pending)
                 VALUES (?, ?, ?, ?, ?, ?, ?, {}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (transaction_id) DO UPDATE SET
                    account_id = EXCLUDED.account_id,
                    amount = EXCLUDED.amount,
                    description = EXCLUDED.description,
                    notes = COALESCE(EXCLUDED.notes, sys_transactions.notes),
                    transaction_date = EXCLUDED.transaction_date,
                    posted_date = EXCLUDED.posted_date,
                    tags = EXCLUDED.tags,
                    external_ids = EXCLUDED.external_ids,
                    parent_transaction_id = EXCLUDED.parent_transaction_id,
                    updated_at = EXCLUDED.updated_at,
                    csv_fingerprint = COALESCE(EXCLUDED.csv_fingerprint, sys_transactions.csv_fingerprint),
                    csv_batch_id = COALESCE(EXCLUDED.csv_batch_id, sys_transactions.csv_batch_id),
                    is_manual = COALESCE(sys_transactions.is_manual, EXCLUDED.is_manual),
                    tags_auto_applied = COALESCE(sys_transactions.tags_auto_applied, EXCLUDED.tags_auto_applied),
                    sf_id = COALESCE(EXCLUDED.sf_id, sys_transactions.sf_id),
                    sf_posted = COALESCE(EXCLUDED.sf_posted, sys_transactions.sf_posted),
                    sf_amount = COALESCE(EXCLUDED.sf_amount, sys_transactions.sf_amount),
                    sf_description = COALESCE(EXCLUDED.sf_description, sys_transactions.sf_description),
                    sf_transacted_at = COALESCE(EXCLUDED.sf_transacted_at, sys_transactions.sf_transacted_at),
                    sf_pending = COALESCE(EXCLUDED.sf_pending, sys_transactions.sf_pending),
                    sf_extra = COALESCE(EXCLUDED.sf_extra, sys_transactions.sf_extra),
                    lf_id = COALESCE(EXCLUDED.lf_id, sys_transactions.lf_id),
                    lf_account_id = COALESCE(EXCLUDED.lf_account_id, sys_transactions.lf_account_id),
                    lf_amount = COALESCE(EXCLUDED.lf_amount, sys_transactions.lf_amount),
                    lf_currency = COALESCE(EXCLUDED.lf_currency, sys_transactions.lf_currency),
                    lf_date = COALESCE(EXCLUDED.lf_date, sys_transactions.lf_date),
                    lf_merchant = COALESCE(EXCLUDED.lf_merchant, sys_transactions.lf_merchant),
                    lf_description = COALESCE(EXCLUDED.lf_description, sys_transactions.lf_description),
                    lf_is_pending = COALESCE(EXCLUDED.lf_is_pending, sys_transactions.lf_is_pending)",
                tags_literal
            );

            conn.execute(
                &sql,
                params![
                    tx.id.to_string(),
                    tx.account_id.to_string(),
                    tx.amount.to_string().parse::<f64>().unwrap_or(0.0),
                    tx.description,
                    tx.notes,
                    tx.transaction_date.to_string(),
                    tx.posted_date.to_string(),
                    external_ids,
                    tx.parent_transaction_id,
                    tx.created_at.to_rfc3339(),
                    tx.updated_at.to_rfc3339(),
                    tx.csv_fingerprint,
                    tx.csv_batch_id,
                    tx.is_manual,
                    tx.tags_auto_applied,
                    tx.sf_id,
                    tx.sf_posted,
                    tx.sf_amount,
                    tx.sf_description,
                    tx.sf_transacted_at,
                    tx.sf_pending,
                    sf_extra,
                    tx.lf_id,
                    tx.lf_account_id,
                    tx.lf_amount
                        .map(|d| d.to_string().parse::<f64>().unwrap_or(0.0)),
                    tx.lf_currency,
                    tx.lf_date.map(|d| d.to_string()),
                    tx.lf_merchant,
                    tx.lf_description,
                    tx.lf_is_pending,
                ],
            )?;

            Ok(())
        })
    }

    /// Add the transactions of an import, and correct the balances. Either all of
    /// it happens, or nothing.
    pub fn save_import(
        &self,
        transactions: &[Transaction],
        old_balances: &[String],
        new_balances: &[BalanceSnapshot],
    ) -> Result<()> {
        self.with_connection_write(|conn| {
            // Rolled back when it's dropped before the commit
            let conn = conn.unchecked_transaction()?;
            insert_transactions(&conn, transactions)?;
            replace_snapshots(&conn, old_balances, new_balances)?;
            conn.commit()?;
            Ok(())
        })
    }

    /// Delete the transactions of an import, and put the balances back. Either all
    /// of it happens, or nothing.
    pub fn undo_import(
        &self,
        batch_id: &str,
        added_balances: &[String],
        replaced_balances: &[BalanceSnapshot],
    ) -> Result<()> {
        self.with_connection_write(|conn| {
            let conn = conn.unchecked_transaction()?;
            conn.execute(
                "DELETE FROM sys_transactions WHERE csv_batch_id = ?",
                params![batch_id],
            )?;
            replace_snapshots(&conn, added_balances, replaced_balances)?;
            conn.commit()?;
            Ok(())
        })
    }

    /// How many of an account's transactions came from a file, for each day
    pub fn count_csv_transactions_by_day(
        &self,
        account_id: &str,
    ) -> Result<std::collections::HashMap<NaiveDate, usize>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT posted_date::VARCHAR, COUNT(*) FROM sys_transactions
                 WHERE account_id = ? AND csv_fingerprint IS NOT NULL GROUP BY 1",
            )?;
            let rows = stmt.query_map([account_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            rows.map(|row| {
                let (day, count) = row?;
                Ok((day.parse()?, count as usize))
            })
            .collect()
        })
    }

    /// Bulk count CSV fingerprints in the database (single connection)
    ///
    /// Returns a HashMap of fingerprint → count for fingerprints that exist.
    /// Used for count-based deduplication: if a CSV has 3 identical rows and
    /// the DB already has 1, we should import 2 more (not skip all 3).
    pub fn get_csv_fingerprint_counts(
        &self,
        fingerprints: &[String],
    ) -> Result<std::collections::HashMap<String, usize>> {
        use std::collections::HashMap;

        if fingerprints.is_empty() {
            return Ok(HashMap::new());
        }

        self.with_connection(|conn| {
            let mut counts = HashMap::new();

            for chunk in fingerprints.chunks(500) {
                let placeholders: Vec<&str> = chunk.iter().map(|_| "?").collect();
                let sql = format!(
                    "SELECT csv_fingerprint, COUNT(*) as cnt FROM sys_transactions WHERE csv_fingerprint IN ({}) GROUP BY csv_fingerprint",
                    placeholders.join(", ")
                );

                let mut stmt = conn.prepare(&sql)?;

                let params: Vec<&dyn duckdb::ToSql> = chunk
                    .iter()
                    .map(|s| s as &dyn duckdb::ToSql)
                    .collect();

                let rows = stmt.query_map(params.as_slice(), |row| {
                    let fp: String = row.get(0)?;
                    let count: i64 = row.get(1)?;
                    Ok((fp, count as usize))
                })?;

                for row in rows {
                    if let Ok((fp, count)) = row {
                        *counts.entry(fp).or_insert(0) += count;
                    }
                }
            }

            Ok(counts)
        })
    }

    // === Bulk transaction operations ===
    // These methods use a single connection for multiple operations to avoid
    // the visibility gap between check and insert that causes duplicate transactions.

    /// Get existing SimpleFIN IDs from a list (single connection)
    ///
    /// Returns a HashSet of sf_ids that already exist in the database.
    /// Used for bulk deduplication during sync.
    pub fn get_existing_sf_ids(
        &self,
        sf_ids: &[String],
    ) -> Result<std::collections::HashSet<String>> {
        use std::collections::HashSet;

        if sf_ids.is_empty() {
            return Ok(HashSet::new());
        }

        self.with_connection(|conn| {
            let mut existing = HashSet::new();

            for chunk in sf_ids.chunks(500) {
                let placeholders: Vec<&str> = chunk.iter().map(|_| "?").collect();
                let sql = format!(
                    "SELECT sf_id FROM sys_transactions WHERE sf_id IN ({})",
                    placeholders.join(", ")
                );

                let mut stmt = conn.prepare(&sql)?;

                let params: Vec<&dyn duckdb::ToSql> =
                    chunk.iter().map(|s| s as &dyn duckdb::ToSql).collect();

                let rows = stmt.query_map(params.as_slice(), |row| {
                    let sf_id: String = row.get(0)?;
                    Ok(sf_id)
                })?;

                for row in rows {
                    if let Ok(sf_id) = row {
                        existing.insert(sf_id);
                    }
                }
            }

            Ok(existing)
        })
    }

    /// Get existing Lunchflow IDs from a list (single connection)
    ///
    /// Returns a HashSet of lf_ids that already exist in the database.
    /// Used for bulk deduplication during sync.
    pub fn get_existing_lf_ids(
        &self,
        lf_ids: &[String],
    ) -> Result<std::collections::HashSet<String>> {
        use std::collections::HashSet;

        if lf_ids.is_empty() {
            return Ok(HashSet::new());
        }

        self.with_connection(|conn| {
            let mut existing = HashSet::new();

            for chunk in lf_ids.chunks(500) {
                let placeholders: Vec<&str> = chunk.iter().map(|_| "?").collect();
                let sql = format!(
                    "SELECT lf_id FROM sys_transactions WHERE lf_id IN ({})",
                    placeholders.join(", ")
                );

                let mut stmt = conn.prepare(&sql)?;

                let params: Vec<&dyn duckdb::ToSql> =
                    chunk.iter().map(|s| s as &dyn duckdb::ToSql).collect();

                let rows = stmt.query_map(params.as_slice(), |row| {
                    let lf_id: String = row.get(0)?;
                    Ok(lf_id)
                })?;

                for row in rows {
                    if let Ok(lf_id) = row {
                        existing.insert(lf_id);
                    }
                }
            }

            Ok(existing)
        })
    }

    /// Bulk insert transactions (single connection, single checkpoint)
    ///
    /// Inserts multiple transactions in a single connection with a single checkpoint
    /// at the end. This is much more efficient than individual upsert_transaction calls
    /// and eliminates the visibility gap that can cause duplicate transactions.
    ///
    /// Returns the number of transactions inserted.
    pub fn bulk_insert_transactions(&self, transactions: &[Transaction]) -> Result<usize> {
        if transactions.is_empty() {
            return Ok(0);
        }
        self.with_connection_write(|conn| insert_transactions(conn, transactions))
    }

    pub fn edit_transaction(&self, id: &str, fields: &TransactionFields) -> Result<()> {
        self.with_connection_write(|conn| {
            let sql = format!(
                "UPDATE sys_transactions SET tags = {}, description = ?, notes = ?,
                        amount = CAST(? AS DECIMAL(15,2)), transaction_date = ?, updated_at = ?
                 WHERE transaction_id = ?",
                format_tags_array(&fields.tags)
            );
            let changed = conn.execute(
                &sql,
                params![
                    fields.description,
                    fields.notes,
                    fields.amount.to_string(),
                    fields.transaction_date.to_string(),
                    Utc::now().to_rfc3339(),
                    id,
                ],
            )?;
            anyhow::ensure!(changed == 1, "This transaction doesn't exist anymore");
            Ok(())
        })
    }

    /// Set the tags of each of these, as chosen by hand.
    pub fn set_transaction_tags(&self, changes: &[TagChange]) -> Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        self.with_connection_write(|conn| {
            let changes: Vec<String> = changes
                .iter()
                .map(|c| {
                    let tags = format_tags_array(&c.tags);
                    format!("({}, {tags}::VARCHAR[])", quote(&c.transaction_id))
                })
                .collect();
            conn.execute(
                &format!(
                    "UPDATE sys_transactions AS t
                     SET tags = c.tags, tags_auto_applied = FALSE, updated_at = ?
                     FROM (VALUES {}) AS c(transaction_id, tags)
                     WHERE t.transaction_id = c.transaction_id",
                    changes.join(", ")
                ),
                params![Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
    }

    /// Hide these. They stay in the database, so a sync doesn't add them again.
    pub fn delete_transactions(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        self.with_connection_write(|conn| mark_deleted(conn, ids))
    }

    /// Hide a transaction and add its parts.
    pub fn split_transaction(&self, id: &str, parts: &[Transaction]) -> Result<()> {
        self.with_connection_write(|conn| {
            // Rolled back when it's dropped before the commit
            let conn = conn.unchecked_transaction()?;
            mark_deleted(&conn, &[id.to_string()])?;
            insert_transactions(&conn, parts)?;
            conn.commit()?;
            Ok(())
        })
    }

    /// Hide the parts of a transaction and show it again.
    pub fn unsplit_transaction(&self, id: &str) -> Result<()> {
        self.with_connection_write(|conn| {
            let conn = conn.unchecked_transaction()?;
            conn.execute(
                "UPDATE sys_transactions SET deleted_at = ? WHERE parent_transaction_id = ?",
                params![Utc::now().to_rfc3339(), id],
            )?;
            let restored = conn.execute(
                "UPDATE sys_transactions SET deleted_at = NULL, updated_at = ?
                 WHERE transaction_id = ?",
                params![Utc::now().to_rfc3339(), id],
            )?;
            anyhow::ensure!(
                restored == 1,
                "The original transaction doesn't exist anymore"
            );
            conn.commit()?;
            Ok(())
        })
    }

    /// Check for duplicate SimpleFIN IDs in the database
    ///
    /// Returns sf_ids that appear more than once. Used by doctor check.
    pub fn check_duplicate_sf_ids(&self) -> Result<Vec<String>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT sf_id FROM sys_transactions
                 WHERE sf_id IS NOT NULL
                 GROUP BY sf_id HAVING COUNT(*) > 1",
            )?;

            let duplicates: Vec<String> = stmt
                .query_map([], |row| row.get(0))?
                .collect::<duckdb::Result<_>>()?;

            Ok(duplicates)
        })
    }

    /// Check for duplicate Lunchflow IDs in the database
    ///
    /// Returns lf_ids that appear more than once. Used by doctor check.
    pub fn check_duplicate_lf_ids(&self) -> Result<Vec<String>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT lf_id FROM sys_transactions
                 WHERE lf_id IS NOT NULL
                 GROUP BY lf_id HAVING COUNT(*) > 1",
            )?;

            let duplicates: Vec<String> = stmt
                .query_map([], |row| row.get(0))?
                .collect::<duckdb::Result<_>>()?;

            Ok(duplicates)
        })
    }

    pub fn get_transaction_by_id(&self, id: &str) -> Result<Option<Transaction>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {TRANSACTION_COLUMNS} FROM sys_transactions WHERE transaction_id = ?"
            ))?;

            let tx = stmt
                .query_row([id], |row| Self::row_to_transaction(row))
                .ok();

            Ok(tx)
        })
    }

    // === Balance snapshot operations ===

    pub fn add_balance_snapshot(&self, snapshot: &BalanceSnapshot) -> Result<()> {
        self.with_connection_write(|conn| insert_balance_snapshot(conn, snapshot))
    }

    pub fn delete_balance_snapshot(&self, id: &str) -> Result<()> {
        self.with_connection_write(|conn| {
            conn.execute(
                "DELETE FROM sys_balance_snapshots WHERE snapshot_id = ?",
                params![id],
            )?;
            Ok(())
        })
    }

    /// Add balances. Either all of them, or none. Returns how many.
    pub fn bulk_insert_balance_snapshots(&self, snapshots: &[BalanceSnapshot]) -> Result<usize> {
        if snapshots.is_empty() {
            return Ok(0);
        }
        self.with_connection_write(|conn| {
            let conn = conn.unchecked_transaction()?;
            replace_snapshots(&conn, &[], snapshots)?;
            conn.commit()?;
            Ok(snapshots.len())
        })
    }

    /// Those of these balances that say something new. A bank sends the same balance with
    /// the same time until it has another one, which can take months.
    pub fn new_balances(&self, snapshots: Vec<BalanceSnapshot>) -> Result<Vec<BalanceSnapshot>> {
        self.with_connection(|conn| {
            let mut is_known = conn.prepare(
                "SELECT coalesce(arg_max(balance, created_at) = ?::DOUBLE::DECIMAL(15, 2), false)
                 FROM sys_balance_snapshots WHERE account_id = ? AND snapshot_time = ?::TIMESTAMP",
            )?;
            let mut new = Vec::new();
            for snapshot in snapshots {
                let balance = snapshot.balance.to_string().parse::<f64>()?;
                let (account, time) = (snapshot.account_id.to_string(), snapshot.snapshot_time);
                let values = params![balance, account, time.to_string()];
                if !is_known.query_row(values, |row| row.get::<_, bool>(0))? {
                    new.push(snapshot);
                }
            }
            Ok(new)
        })
    }

    pub fn get_balance_snapshots(&self, account_id: Option<&str>) -> Result<Vec<BalanceSnapshot>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT snapshot_id, account_id, balance, snapshot_time::VARCHAR, source, created_at::VARCHAR, updated_at::VARCHAR
                 FROM sys_balance_snapshots WHERE account_id = COALESCE(?, account_id)
                 ORDER BY snapshot_time DESC",
            )?;
            let snapshots = stmt
                .query_map([account_id], Self::row_to_balance_snapshot)?
                .collect::<duckdb::Result<_>>()?;
            Ok(snapshots)
        })
    }

    /// Replace all balances an account has from one day up to another. Either all
    /// of it happens, or nothing. Returns how many there were.
    pub fn replace_balances_between(
        &self,
        account_id: &str,
        first: NaiveDate,
        last: NaiveDate,
        new: &[BalanceSnapshot],
    ) -> Result<usize> {
        self.with_connection_write(|conn| {
            // Rolled back when it's dropped before the commit
            let conn = conn.unchecked_transaction()?;
            let deleted = conn.execute(
                "DELETE FROM sys_balance_snapshots
                 WHERE account_id = ? AND CAST(snapshot_time AS DATE) BETWEEN ? AND ?",
                params![account_id, first.to_string(), last.to_string()],
            )?;
            replace_snapshots(&conn, &[], new)?;
            conn.commit()?;
            Ok(deleted)
        })
    }

    fn row_to_balance_snapshot(row: &duckdb::Row) -> duckdb::Result<BalanceSnapshot> {
        let time: String = row.get(3)?;
        let time = NaiveDateTime::parse_from_str(&time, TIMESTAMP).map_err(|e| {
            duckdb::Error::FromSqlConversionFailure(3, duckdb::types::Type::Text, Box::new(e))
        })?;
        Ok(BalanceSnapshot {
            id: row.get(0)?,
            account_id: row.get(1)?,
            balance: read_decimal(row, 2)?,
            snapshot_time: time,
            source: row.get(4)?,
            created_at: parse_timestamp(&row.get::<_, String>(5).unwrap_or_default()),
            updated_at: parse_timestamp(&row.get::<_, String>(6).unwrap_or_default()),
        })
    }

    // === Query operations ===

    pub fn execute_query(&self, sql: &str) -> Result<QueryResult> {
        // Same path as every other read: sqlparser validation + a DuckDB
        // read-only connection. Kept as an alias so existing callers and
        // tests don't churn.
        self.execute_query_readonly(sql)
    }

    /// Execute a read-only SQL query.
    ///
    /// Read-only is enforced in three layers: this method rejects any
    /// statement that isn't a pure read (parsed from the AST, so comments and
    /// whitespace can't disguise it); the DuckDB connection is opened in
    /// READ_ONLY mode (engine-level write protection); and that connection has
    /// external filesystem access disabled (so a read like
    /// `SELECT ... FROM read_text('hub-token')` can't reach the host). This is
    /// the authorization boundary for the MCP `query` tool — a read-scoped
    /// caller must not be able to write data, write files, or read files.
    pub fn execute_query_readonly(&self, sql: &str) -> Result<QueryResult> {
        let is_read = parse_statements(sql)?
            .map(|stmts| statements_are_read_only(&stmts))
            .unwrap_or(false); // CHECKPOINT/VACUUM aren't reads
        if !is_read {
            anyhow::bail!("Only read-only queries are allowed");
        }

        self.with_readonly_connection(|conn| {
            let mut stmt = conn.prepare(sql)?;
            let mut result_rows = stmt.query([])?;

            let mut rows: Vec<Vec<serde_json::Value>> = Vec::new();
            let mut column_count = 0;

            while let Some(row) = result_rows.next()? {
                if rows.is_empty() {
                    column_count = row.as_ref().column_count();
                }

                let mut row_values: Vec<serde_json::Value> = Vec::new();
                for i in 0..column_count {
                    let value = Self::get_column_value(row, i);
                    row_values.push(value);
                }
                rows.push(row_values);
            }

            drop(result_rows);

            let columns: Vec<String> = if column_count > 0 {
                (0..column_count)
                    .map(|i| {
                        stmt.column_name(i)
                            .map(|s| s.to_string())
                            .unwrap_or_else(|_| format!("col{}", i))
                    })
                    .collect()
            } else {
                let count = stmt.column_count();
                (0..count)
                    .map(|i| {
                        stmt.column_name(i)
                            .map(|s| s.to_string())
                            .unwrap_or_else(|_| format!("col{}", i))
                    })
                    .collect()
            };

            let row_count = rows.len();

            Ok(QueryResult {
                columns,
                rows,
                row_count,
            })
        })
    }

    /// Execute arbitrary SQL (read or write)
    ///
    /// Unlike `execute_query`, this method allows both SELECT and write operations.
    /// For SELECT queries, returns columns and rows.
    /// For write queries (INSERT/UPDATE/DELETE), returns affected_rows count.
    pub fn execute_sql(&self, sql: &str) -> Result<QueryResult> {
        // Parse once: validates syntax and classifies read vs write from the
        // AST (comment- and whitespace-proof). CHECKPOINT/VACUUM parse as
        // None and take the write-shaped path, as before.
        let is_select = parse_statements(sql)?
            .map(|stmts| statements_are_read_only(&stmts))
            .unwrap_or(false);

        if is_select {
            self.with_connection(|conn| {
                // Read query - return columns and rows
                let mut stmt = conn.prepare(sql)?;
                let mut result_rows = stmt.query([])?;

                let mut rows: Vec<Vec<serde_json::Value>> = Vec::new();
                let mut column_count = 0;

                while let Some(row) = result_rows.next()? {
                    if rows.is_empty() {
                        column_count = row.as_ref().column_count();
                    }

                    let mut row_values: Vec<serde_json::Value> = Vec::new();
                    for i in 0..column_count {
                        let value = Self::get_column_value(row, i);
                        row_values.push(value);
                    }
                    rows.push(row_values);
                }

                drop(result_rows);

                let columns: Vec<String> = if column_count > 0 {
                    (0..column_count)
                        .map(|i| {
                            stmt.column_name(i)
                                .map(|s| s.to_string())
                                .unwrap_or_else(|_| format!("col{}", i))
                        })
                        .collect()
                } else {
                    let count = stmt.column_count();
                    (0..count)
                        .map(|i| {
                            stmt.column_name(i)
                                .map(|s| s.to_string())
                                .unwrap_or_else(|_| format!("col{}", i))
                        })
                        .collect()
                };

                let row_count = rows.len();

                Ok(QueryResult {
                    columns,
                    rows,
                    row_count,
                })
            })
        } else {
            self.with_connection_write(|conn| {
                // Write query - return affected rows
                let affected = conn.execute(sql, [])?;

                Ok(QueryResult {
                    columns: vec!["affected_rows".to_string()],
                    rows: vec![vec![serde_json::json!(affected)]],
                    row_count: 1,
                })
            })
        }
    }

    /// What a write would do, tried on a copy that's thrown away. The SQL never gets to
    /// this database, so whatever it says and however it ends, nothing in here changes.
    pub fn preview_write(&self, sql: &str) -> Result<QueryResult> {
        let statements = parse_statements(sql)?;
        if statements.as_ref().is_some_and(|s| s.len() != 1) {
            return Err(anyhow!("Preview one statement at a time"));
        }
        if statements.is_some_and(|s| statements_are_read_only(&s)) {
            return Err(anyhow!("This doesn't change anything, so just run it"));
        }

        let dir = tempfile::TempDir::new()?;
        let copy = {
            let _lock = self.acquire_lock()?;
            copy_with_changes(&self.db_path, dir.path())?
        };
        let conn = Self::try_open_connection(&copy, self.encryption_key.as_deref())?;
        // From here on DuckDB doesn't open any other file, whatever the SQL says.
        conn.execute_batch("SET enable_external_access = false")?;
        let affected = conn.execute(sql, [])?;
        Ok(QueryResult {
            columns: vec!["would_affect_rows".to_string()],
            rows: vec![vec![serde_json::json!(affected)]],
            row_count: 1,
        })
    }

    /// Execute a write at most once per `idempotency_key`.
    ///
    /// The write and its receipt commit in one transaction under the DB lock,
    /// so a retried call (same key) gets the stored result back instead of
    /// running the write again: `(result, replayed)`. Reusing a key for
    /// different SQL is an error. Read-only SQL runs normally with no receipt.
    pub fn execute_sql_idempotent(
        &self,
        sql: &str,
        idempotency_key: &str,
    ) -> Result<(QueryResult, bool)> {
        let key = idempotency_key.trim();
        if key.is_empty() || key.len() > 200 {
            return Err(anyhow!("idempotency_key must be 1-200 characters"));
        }
        let is_select = parse_statements(sql)?
            .map(|stmts| statements_are_read_only(&stmts))
            .unwrap_or(false);
        if is_select {
            return Ok((self.execute_sql(sql)?, false));
        }

        use duckdb::OptionalExt;
        use sha2::{Digest, Sha256};
        let sql_hash = format!("{:x}", Sha256::digest(sql.trim().as_bytes()));

        self.with_connection_write(|conn| {
            let existing: Option<(String, String)> = conn
                .query_row(
                    "SELECT sql_hash, result FROM sys_write_receipts WHERE idempotency_key = ?",
                    params![key],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((stored_hash, stored_result)) = existing {
                if stored_hash != sql_hash {
                    return Err(anyhow!(
                        "idempotency_key was already used for a different query; use a new key for a new write"
                    ));
                }
                let result: QueryResult = serde_json::from_str(&stored_result)
                    .context("Stored write receipt is unreadable")?;
                return Ok((result, true));
            }

            conn.execute_batch("BEGIN TRANSACTION")?;
            let outcome = (|| -> Result<QueryResult> {
                let affected = conn.execute(sql, [])?;
                let result = QueryResult {
                    columns: vec!["affected_rows".to_string()],
                    rows: vec![vec![serde_json::json!(affected)]],
                    row_count: 1,
                };
                conn.execute(
                    "DELETE FROM sys_write_receipts WHERE created_at < now()::TIMESTAMP - INTERVAL 30 DAY",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO sys_write_receipts (idempotency_key, sql_hash, result) VALUES (?, ?, ?)",
                    params![key, sql_hash, serde_json::to_string(&result)?],
                )?;
                Ok(result)
            })();
            match outcome {
                Ok(result) => {
                    conn.execute_batch("COMMIT")?;
                    Ok((result, false))
                }
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    Err(e)
                }
            }
        })
    }

    /// Several statements in a row, such as a plugin's tables
    pub fn execute_script(&self, sql: &str) -> Result<()> {
        self.with_connection_write(|conn| Ok(conn.execute_batch(sql)?))
    }

    /// Several changes, each with its parameters. Either all of them happen or none. Returns how
    /// many rows were changed.
    pub fn execute_all_with_params(
        &self,
        statements: &[(String, Vec<serde_json::Value>)],
    ) -> Result<usize> {
        self.with_connection_write(|conn| {
            conn.execute_batch("BEGIN TRANSACTION")?;
            let mut changed = 0;
            for (sql, params) in statements {
                let params: Vec<_> = params.iter().map(Self::json_to_duckdb_param).collect();
                let params: Vec<&dyn duckdb::ToSql> = params.iter().map(|p| p.as_ref()).collect();
                match conn.execute(sql, params.as_slice()) {
                    Ok(rows) => changed += rows,
                    Err(e) => {
                        let _ = conn.execute_batch("ROLLBACK");
                        return Err(e.into());
                    }
                }
            }
            conn.execute_batch("COMMIT")?;
            Ok(changed)
        })
    }

    /// Execute parameterized SQL (read or write)
    ///
    /// Parameters are passed as JSON values and bound to ? placeholders.
    pub fn execute_sql_with_params(
        &self,
        sql: &str,
        params: &[serde_json::Value],
    ) -> Result<QueryResult> {
        // Parse once: validates syntax and classifies read vs write from the
        // AST (comment- and whitespace-proof).
        let is_select = parse_statements(sql)?
            .map(|stmts| statements_are_read_only(&stmts))
            .unwrap_or(false);

        // Convert JSON params to DuckDB params
        let duckdb_params: Vec<Box<dyn duckdb::ToSql>> = params
            .iter()
            .map(|v| Self::json_to_duckdb_param(v))
            .collect();
        let param_refs: Vec<&dyn duckdb::ToSql> =
            duckdb_params.iter().map(|b| b.as_ref()).collect();

        if is_select {
            self.with_connection(|conn| {
                // Read query - return columns and rows
                let mut stmt = conn.prepare(sql)?;
                let mut result_rows = stmt.query(param_refs.as_slice())?;

                let mut rows: Vec<Vec<serde_json::Value>> = Vec::new();
                let mut column_count = 0;

                while let Some(row) = result_rows.next()? {
                    if rows.is_empty() {
                        column_count = row.as_ref().column_count();
                    }

                    let mut row_values: Vec<serde_json::Value> = Vec::new();
                    for i in 0..column_count {
                        let value = Self::get_column_value(row, i);
                        row_values.push(value);
                    }
                    rows.push(row_values);
                }

                drop(result_rows);

                let columns: Vec<String> = if column_count > 0 {
                    (0..column_count)
                        .map(|i| {
                            stmt.column_name(i)
                                .map(|s| s.to_string())
                                .unwrap_or_else(|_| format!("col{}", i))
                        })
                        .collect()
                } else {
                    let count = stmt.column_count();
                    (0..count)
                        .map(|i| {
                            stmt.column_name(i)
                                .map(|s| s.to_string())
                                .unwrap_or_else(|_| format!("col{}", i))
                        })
                        .collect()
                };

                let row_count = rows.len();

                Ok(QueryResult {
                    columns,
                    rows,
                    row_count,
                })
            })
        } else {
            self.with_connection_write(|conn| {
                // Write query - return affected rows
                let mut stmt = conn.prepare(sql)?;
                let affected = stmt.execute(param_refs.as_slice())?;

                Ok(QueryResult {
                    columns: vec!["affected_rows".to_string()],
                    rows: vec![vec![serde_json::json!(affected)]],
                    row_count: 1,
                })
            })
        }
    }

    /// Convert JSON value to DuckDB parameter
    fn json_to_duckdb_param(value: &serde_json::Value) -> Box<dyn duckdb::ToSql> {
        match value {
            serde_json::Value::Null => Box::new(None::<String>),
            serde_json::Value::Bool(b) => Box::new(*b),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Box::new(i)
                } else if let Some(f) = n.as_f64() {
                    Box::new(f)
                } else {
                    Box::new(n.to_string())
                }
            }
            serde_json::Value::String(s) => Box::new(s.clone()),
            serde_json::Value::Array(arr) => {
                // Convert array to comma-separated string
                let strings: Vec<String> = arr
                    .iter()
                    .map(|v| match v {
                        serde_json::Value::String(s) => s.clone(),
                        _ => v.to_string(),
                    })
                    .collect();
                Box::new(strings.join(","))
            }
            serde_json::Value::Object(_) => {
                // Convert object to JSON string
                Box::new(value.to_string())
            }
        }
    }

    fn get_column_value(row: &duckdb::Row, idx: usize) -> serde_json::Value {
        use duckdb::types::ValueRef;

        // Use get_ref to get the raw ValueRef, which handles all types including arrays
        match row.get_ref(idx) {
            Ok(ValueRef::Null) => serde_json::Value::Null,
            Ok(ValueRef::Boolean(b)) => serde_json::Value::Bool(b),
            Ok(ValueRef::TinyInt(i)) => serde_json::json!(i),
            Ok(ValueRef::SmallInt(i)) => serde_json::json!(i),
            Ok(ValueRef::Int(i)) => serde_json::json!(i),
            Ok(ValueRef::BigInt(i)) => serde_json::json!(i),
            Ok(ValueRef::HugeInt(i)) => serde_json::json!(i.to_string()),
            Ok(ValueRef::UTinyInt(i)) => serde_json::json!(i),
            Ok(ValueRef::USmallInt(i)) => serde_json::json!(i),
            Ok(ValueRef::UInt(i)) => serde_json::json!(i),
            Ok(ValueRef::UBigInt(i)) => serde_json::json!(i),
            Ok(ValueRef::Float(f)) => serde_json::json!(f),
            Ok(ValueRef::Double(f)) => serde_json::json!(f),
            Ok(ValueRef::Decimal(d)) => {
                // Convert Decimal to f64 for JSON compatibility
                // This matches the old Arrow-based behavior
                use std::str::FromStr;
                let s = d.to_string();
                match f64::from_str(&s) {
                    Ok(f) => serde_json::json!(f),
                    Err(_) => serde_json::Value::String(s), // Fallback for very large decimals
                }
            }
            Ok(ValueRef::Text(bytes)) => {
                let s = String::from_utf8_lossy(bytes).to_string();
                serde_json::Value::String(s)
            }
            Ok(ValueRef::Blob(bytes)) => {
                serde_json::Value::String(format!("<blob {} bytes>", bytes.len()))
            }
            Ok(ValueRef::Date32(d)) => {
                // Days since epoch
                let epoch = chrono::NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
                let date = epoch + chrono::Duration::days(d as i64);
                serde_json::Value::String(date.to_string())
            }
            Ok(ValueRef::Timestamp(_, ts)) => {
                // Microseconds since epoch
                let dt = chrono::DateTime::from_timestamp_micros(ts)
                    .map(|dt| dt.to_rfc3339())
                    .unwrap_or_else(|| ts.to_string());
                serde_json::Value::String(dt)
            }
            Ok(ValueRef::Time64(_, t)) => serde_json::json!(t),
            Ok(ValueRef::Interval {
                months,
                days,
                nanos,
            }) => {
                serde_json::json!({
                    "months": months,
                    "days": days,
                    "nanos": nanos
                })
            }
            Ok(ValueRef::List(list_type, list_idx)) => {
                // Handle VARCHAR[] arrays
                Self::list_to_json(&list_type, list_idx)
            }
            Ok(ValueRef::Enum(_, idx)) => serde_json::json!(idx),
            Ok(ValueRef::Struct(arr, idx)) => {
                // Convert struct to object
                Self::struct_to_json(arr, idx)
            }
            _ => serde_json::Value::Null,
        }
    }

    fn list_to_json(list_type: &duckdb::types::ListType, idx: usize) -> serde_json::Value {
        use duckdb::arrow::array::{Array, StringArray};

        // Get the list array and extract values at the given index
        match list_type {
            duckdb::types::ListType::Regular(arr) => {
                if arr.is_null(idx) {
                    return serde_json::Value::Null;
                }
                let values = arr.value(idx);
                // Try to convert to string array
                if let Some(str_arr) = values.as_any().downcast_ref::<StringArray>() {
                    let items: Vec<serde_json::Value> = (0..str_arr.len())
                        .map(|i| {
                            if str_arr.is_null(i) {
                                serde_json::Value::Null
                            } else {
                                serde_json::Value::String(str_arr.value(i).to_string())
                            }
                        })
                        .collect();
                    serde_json::Value::Array(items)
                } else {
                    // Fallback: convert to string representation
                    serde_json::Value::String(format!("{:?}", values))
                }
            }
            duckdb::types::ListType::Large(arr) => {
                if arr.is_null(idx) {
                    return serde_json::Value::Null;
                }
                let values = arr.value(idx);
                if let Some(str_arr) = values.as_any().downcast_ref::<StringArray>() {
                    let items: Vec<serde_json::Value> = (0..str_arr.len())
                        .map(|i| {
                            if str_arr.is_null(i) {
                                serde_json::Value::Null
                            } else {
                                serde_json::Value::String(str_arr.value(i).to_string())
                            }
                        })
                        .collect();
                    serde_json::Value::Array(items)
                } else {
                    serde_json::Value::String(format!("{:?}", values))
                }
            }
        }
    }

    fn struct_to_json(arr: &duckdb::arrow::array::StructArray, idx: usize) -> serde_json::Value {
        use duckdb::arrow::array::Array;

        if arr.is_null(idx) {
            return serde_json::Value::Null;
        }

        let mut obj = serde_json::Map::new();
        for (field_idx, field) in arr.fields().iter().enumerate() {
            let col = arr.column(field_idx);
            // Simplified: just get string representation
            if col.is_null(idx) {
                obj.insert(field.name().clone(), serde_json::Value::Null);
            } else {
                obj.insert(
                    field.name().clone(),
                    serde_json::Value::String(format!("{:?}", col)),
                );
            }
        }
        serde_json::Value::Object(obj)
    }

    // === Integration operations ===

    pub fn get_integrations(&self) -> Result<Vec<Integration>> {
        self.with_connection(|conn| {
            let mut stmt = conn
                .prepare("SELECT integration_name, integration_settings FROM sys_integrations")?;

            let integrations = stmt
                .query_map([], |row| {
                    let name: String = row.get(0)?;
                    let settings_json: String = row.get(1)?;
                    let settings: serde_json::Value =
                        serde_json::from_str(&settings_json).unwrap_or(serde_json::json!({}));
                    Ok(Integration { name, settings })
                })?
                .collect::<duckdb::Result<_>>()?;

            Ok(integrations)
        })
    }

    pub fn upsert_integration(&self, name: &str, settings: &serde_json::Value) -> Result<()> {
        let settings_json = serde_json::to_string(settings)?;
        let now = chrono::Utc::now().to_rfc3339();

        self.with_connection_write(|conn| {
            conn.execute(
                "INSERT INTO sys_integrations (integration_name, integration_settings, created_at, updated_at)
                 VALUES (?, ?, ?, ?)
                 ON CONFLICT (integration_name) DO UPDATE SET
                    integration_settings = EXCLUDED.integration_settings,
                    updated_at = EXCLUDED.updated_at",
                params![name, settings_json, now, now],
            )?;

            Ok(())
        })
    }

    /// Change some of an integration's settings, and leave the others as they are.
    pub fn change_integration(
        &self,
        name: &str,
        change: impl FnOnce(&mut serde_json::Value),
    ) -> Result<()> {
        self.with_connection_write(|conn| {
            let settings: Option<String> = conn
                .query_row(
                    "SELECT integration_settings::VARCHAR FROM sys_integrations WHERE integration_name = ?",
                    params![name],
                    |row| row.get(0),
                )
                .with_context(|| format!("{name} isn't connected"))?;
            let mut settings = match settings {
                Some(json) => serde_json::from_str(&json)?,
                None => serde_json::json!({}),
            };
            change(&mut settings);
            conn.execute(
                "UPDATE sys_integrations SET integration_settings = ? WHERE integration_name = ?",
                params![settings.to_string(), name],
            )?;
            Ok(())
        })
    }

    pub fn delete_integration(&self, name: &str) -> Result<bool> {
        self.with_connection_write(|conn| {
            let rows = conn.execute(
                "DELETE FROM sys_integrations WHERE integration_name = ?",
                params![name],
            )?;
            Ok(rows > 0)
        })
    }

    /// Record that an integration just finished a sync without an error.
    pub fn mark_integration_synced(&self, name: &str, at: DateTime<Utc>) -> Result<()> {
        let at = at.naive_utc().format("%Y-%m-%d %H:%M:%S").to_string();
        self.with_connection_write(|conn| {
            conn.execute(
                "UPDATE sys_integrations SET last_synced_at = CAST(? AS TIMESTAMP)
                 WHERE integration_name = ?",
                params![at, name],
            )?;
            Ok(())
        })
    }

    /// Each integration's name and last successful sync time (UTC, RFC 3339),
    /// ordered by name.
    pub fn get_integration_sync_times(&self) -> Result<Vec<(String, Option<String>)>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT integration_name, strftime(last_synced_at, '%Y-%m-%dT%H:%M:%SZ')
                 FROM sys_integrations ORDER BY integration_name",
            )?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<duckdb::Result<_>>()?;
            Ok(rows)
        })
    }

    /// Up to when each account has everything from its bank (UTC, RFC 3339), by account
    /// id. Accounts that don't get transactions from a bank are absent.
    pub fn get_account_sync_times(&self) -> Result<HashMap<String, String>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT account_id, strftime(last_synced_at, '%Y-%m-%dT%H:%M:%SZ')
                 FROM sys_account_syncs",
            )?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<duckdb::Result<_>>()?;
            Ok(rows)
        })
    }

    /// Date of each account's latest balance snapshot, keyed by account id.
    /// Accounts with no snapshots are absent.
    pub fn get_latest_snapshot_dates(&self) -> Result<HashMap<String, NaiveDate>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT account_id, strftime(max(snapshot_time), '%Y-%m-%d')
                 FROM sys_balance_snapshots GROUP BY account_id",
            )?;
            let rows = stmt
                .query_map([], |row| {
                    let id: String = row.get(0)?;
                    let date: String = row.get(1)?;
                    Ok((id, date))
                })?
                .collect::<duckdb::Result<Vec<_>>>()?;
            Ok(rows
                .into_iter()
                .filter_map(|(id, d)| {
                    NaiveDate::parse_from_str(&d, "%Y-%m-%d")
                        .ok()
                        .map(|d| (id, d))
                })
                .collect())
        })
    }

    // === Maintenance operations ===

    pub fn compact(&self) -> Result<()> {
        // Acquire lock for the entire compaction operation
        let _lock = self.acquire_lock()?;
        if cfg!(windows) {
            check_key(&self.db_path, self.encryption_key.as_deref())?;
        }

        Self::finish_last_changes(&self.db_path, self.encryption_key.as_deref())?;

        self.write_next_to_it(|copy| self.write_compacted(copy))
    }

    /// Write a copy of the database without the free space in it.
    ///
    /// VACUUM doesn't do that in DuckDB, only COPY FROM DATABASE does:
    /// https://duckdb.org/docs/stable/operations_manual/footprint_of_duckdb/reclaiming_space
    fn write_compacted(&self, copy: &Path) -> Result<()> {
        let conn = Connection::open_in_memory_with_flags(base_config()?)?;
        if self.encryption_key.is_some() {
            ensure_encryption_support(&conn)?;
        }
        let key = self.encryption_key.as_deref();
        attach(&conn, &self.db_path, "old", key, true)?;
        attach(&conn, copy, "new", key, false)?;
        // One thread, because of foreign keys (DuckDB issue #16785)
        conn.execute_batch("SET threads TO 1; COPY FROM DATABASE old TO new")?;
        // DETACH does this too, but doesn't say so if it fails (a full disk). Then the
        // database would be replaced by an empty one.
        conn.execute_batch("CHECKPOINT new; DETACH new")?;
        // What replaces everything is read once before.
        attach(&conn, copy, "new", key, true)?;
        compare(&conn)?;
        conn.execute_batch("DETACH new; DETACH old")?;
        Ok(())
    }

    /// Share of the database file's blocks that are free (0.0..=1.0), i.e.
    /// how much a compaction would reclaim.
    pub fn free_block_ratio(&self) -> Result<f64> {
        self.with_connection(|conn| {
            let (free, total): (i64, i64) = conn.query_row(
                "SELECT free_blocks, total_blocks FROM pragma_database_size()
                 WHERE database_name = current_database()",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok(if total > 0 {
                free as f64 / total as f64
            } else {
                0.0
            })
        })
    }

    pub fn get_db_size(&self) -> Result<u64> {
        // Get actual file size from filesystem
        let metadata = std::fs::metadata(&self.db_path)?;
        Ok(metadata.len())
    }

    // === Doctor checks ===

    pub fn check_orphaned_transactions(&self) -> Result<Vec<String>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT t.transaction_id FROM sys_transactions t
                 LEFT JOIN sys_accounts a ON t.account_id = a.account_id
                 WHERE a.account_id IS NULL AND t.deleted_at IS NULL",
            )?;

            let orphans: Vec<String> = stmt
                .query_map([], |row| row.get(0))?
                .collect::<duckdb::Result<_>>()?;

            Ok(orphans)
        })
    }

    pub fn check_orphaned_snapshots(&self) -> Result<Vec<String>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT s.snapshot_id FROM sys_balance_snapshots s
                 LEFT JOIN sys_accounts a ON s.account_id = a.account_id
                 WHERE a.account_id IS NULL",
            )?;

            let orphans: Vec<String> = stmt
                .query_map([], |row| row.get(0))?
                .collect::<duckdb::Result<_>>()?;

            Ok(orphans)
        })
    }

    pub fn count_untagged_transactions(&self) -> Result<i64> {
        self.with_connection(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM sys_transactions
                 WHERE (tags IS NULL OR len(tags) = 0)
                 AND deleted_at IS NULL",
                [],
                |row| row.get(0),
            )?;
            Ok(count)
        })
    }

    /// Check for transactions with unreasonable dates (before 1970 or more than 1 year in
    /// future): id, date, description, amount, currency
    pub fn check_date_sanity(&self) -> Result<Vec<(String, String, String, Decimal, String)>> {
        self.with_connection(|conn| {
            // Use Rust-computed date to avoid ICU extension dependency
            let one_year_future = (chrono::Utc::now() + chrono::Duration::days(365))
                .format("%Y-%m-%d")
                .to_string();
            let mut stmt = conn.prepare(
                "SELECT t.transaction_id, t.transaction_date::VARCHAR, coalesce(t.description, ''),
                        t.amount, coalesce(a.currency, 'USD')
                 FROM sys_transactions t
                 LEFT JOIN sys_accounts a USING (account_id)
                 WHERE t.deleted_at IS NULL
                   AND (t.transaction_date > ?
                        OR t.transaction_date < '1970-01-01')
                 LIMIT 100",
            )?;
            let results = stmt
                .query_map(params![one_year_future], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        read_decimal(row, 3)?,
                        row.get(4)?,
                    ))
                })?
                .collect::<duckdb::Result<_>>()?;
            Ok(results)
        })
    }

    /// Check if a table exists
    pub fn table_exists(&self, table_name: &str) -> Result<bool> {
        self.with_connection(|conn| {
            // Split schema.table if present
            let (schema, table) = if table_name.contains('.') {
                let parts: Vec<&str> = table_name.split('.').collect();
                (parts[0], parts[1])
            } else {
                ("main", table_name)
            };

            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM information_schema.tables
                 WHERE table_schema = ? AND table_name = ?",
                [schema, table],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        })
    }

    /// Check if a schema exists
    pub fn schema_exists(&self, schema_name: &str) -> Result<bool> {
        self.with_connection(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM information_schema.schemata
                 WHERE schema_name = ?",
                [schema_name],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        })
    }

    // ========================================================================
    // Auto-Tag Rules
    // ========================================================================

    /// Get all enabled auto-tag rules, ordered by sort_order
    pub fn get_enabled_auto_tag_rules(&self) -> Result<Vec<AutoTagRule>> {
        self.with_connection(|conn| {
            let mut stmt = conn.prepare(
                "SELECT rule_id, name, sql_condition, to_json(tags)::VARCHAR, enabled, sort_order
                 FROM sys_transactions_rules
                 WHERE enabled = true
                 ORDER BY sort_order, created_at",
            )?;

            let rules = stmt.query_map([], |row| {
                Ok(AutoTagRule {
                    rule_id: row.get(0)?,
                    name: row.get(1)?,
                    sql_condition: row.get(2)?,
                    tags: read_tags(row, 3)?,
                    enabled: row.get(4)?,
                    sort_order: row.get(5)?,
                })
            })?;

            let mut result = Vec::new();
            for rule in rules {
                result.push(rule?);
            }
            Ok(result)
        })
    }

    /// Add a rule's tags to the transactions that match its condition: these, or
    /// all of them. Returns the ones that didn't have all the tags yet.
    pub fn apply_rule(
        &self,
        tx_ids: Option<&[String]>,
        sql_condition: &str,
        tags: &[String],
    ) -> Result<Vec<String>> {
        if tx_ids.is_some_and(|ids| ids.is_empty()) || tags.is_empty() {
            return Ok(Vec::new());
        }

        self.with_connection_write(|conn| {
            let among = match tx_ids {
                Some(ids) => {
                    let ids: Vec<String> = ids.iter().map(|id| quote(id)).collect();
                    format!("transaction_id IN ({})", ids.join(", "))
                }
                None => "true".to_string(),
            };
            let new = format_tags_array(tags);
            let sql = format!(
                "UPDATE sys_transactions
                 SET tags = list_concat(
                         COALESCE(tags, []),
                         [t FOR t IN {new} IF NOT list_contains(COALESCE(tags, []), t)]
                     ),
                     tags_auto_applied = TRUE,
                     updated_at = CURRENT_TIMESTAMP
                 WHERE transaction_id IN (
                     SELECT transaction_id FROM transactions WHERE {among} AND ({sql_condition}\n)
                 )
                 AND NOT list_has_all(COALESCE(tags, []), {new})
                 RETURNING transaction_id"
            );
            let mut stmt = conn.prepare(&sql)?;
            let changed = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<duckdb::Result<Vec<_>>>()?;
            Ok(changed)
        })
    }

    /// Add a rule at the end of the list, or change the one with this id.
    pub fn save_rule(&self, rule: &RuleFields) -> Result<()> {
        let display = rule.display_conditions.as_ref().map(|d| d.to_string());
        let tags = format_tags_array(&rule.tags);
        self.with_connection_write(|conn| {
            let now = Utc::now().to_rfc3339();
            let changed = conn.execute(
                &format!(
                    "UPDATE sys_transactions_rules SET name = ?, sql_condition = ?,
                            display_conditions = ?, tags = {tags}, enabled = ?, updated_at = ?
                     WHERE rule_id = ?"
                ),
                params![
                    rule.name,
                    rule.sql_condition,
                    display,
                    rule.enabled,
                    now,
                    rule.id
                ],
            )?;
            if changed == 0 {
                conn.execute(
                    &format!(
                        "INSERT INTO sys_transactions_rules (rule_id, name, sql_condition,
                                display_conditions, tags, enabled, sort_order, created_at, updated_at)
                         SELECT ?, ?, ?, ?, {tags}, ?, COALESCE(MAX(sort_order), -1) + 1,
                                ?::TIMESTAMP, ?::TIMESTAMP
                         FROM sys_transactions_rules"
                    ),
                    params![
                        rule.id,
                        rule.name,
                        rule.sql_condition,
                        display,
                        rule.enabled,
                        now,
                        now
                    ],
                )?;
            }
            Ok(())
        })
    }

    pub fn delete_rule(&self, id: &str) -> Result<()> {
        self.with_connection_write(|conn| {
            conn.execute(
                "DELETE FROM sys_transactions_rules WHERE rule_id = ?",
                params![id],
            )?;
            Ok(())
        })
    }
}

/// Query result structure
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<serde_json::Value>>,
    pub row_count: usize,
}

/// Integration info
#[derive(Debug, Clone)]
pub struct Integration {
    pub name: String,
    pub settings: serde_json::Value,
}

// Helper functions

/// How DuckDB writes a timestamp
const TIMESTAMP: &str = "%Y-%m-%d %H:%M:%S%.f";

fn parse_timestamp(s: &str) -> DateTime<Utc> {
    NaiveDateTime::parse_from_str(s, TIMESTAMP)
        .map(|time| time.and_utc())
        .unwrap_or_else(|_| Utc::now())
}

fn parse_date(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap_or_else(|_| Utc::now().date_naive())
}

/// Format tags as a DuckDB array literal: ['tag1', 'tag2']
fn format_tags_array(tags: &[String]) -> String {
    let tags: Vec<String> = tags.iter().map(|t| quote(t)).collect();
    format!("[{}]", tags.join(", "))
}

/// Text as part of a statement
fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Read an amount of money. `row.get::<f64>()` rounds decimals to whole numbers.
fn read_decimal(row: &duckdb::Row, index: usize) -> duckdb::Result<Decimal> {
    match row.get_ref(index)? {
        duckdb::types::ValueRef::Decimal(value) => Ok(value),
        other => Err(duckdb::Error::InvalidColumnType(
            index,
            "amount".to_string(),
            other.data_type(),
        )),
    }
}

fn insert_balance_snapshot(conn: &Connection, snapshot: &BalanceSnapshot) -> Result<()> {
    conn.execute(
        "INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        params![
            snapshot.id,
            snapshot.account_id.to_string(),
            snapshot.balance.to_string().parse::<f64>().unwrap_or(0.0),
            snapshot.snapshot_time.to_string(),
            snapshot.source,
            snapshot.created_at.to_rfc3339(),
            snapshot.updated_at.to_rfc3339(),
        ],
    )?;
    Ok(())
}

fn mark_deleted(conn: &Connection, ids: &[String]) -> Result<()> {
    let ids: Vec<String> = ids.iter().map(|id| quote(id)).collect();
    let sql = format!(
        "UPDATE sys_transactions SET deleted_at = ? WHERE transaction_id IN ({})",
        ids.join(", ")
    );
    conn.execute(&sql, params![Utc::now().to_rfc3339()])?;
    Ok(())
}

fn replace_snapshots(conn: &Connection, old: &[String], new: &[BalanceSnapshot]) -> Result<()> {
    for id in old {
        conn.execute(
            "DELETE FROM sys_balance_snapshots WHERE snapshot_id = ?",
            params![id],
        )?;
    }
    for snapshot in new {
        insert_balance_snapshot(conn, snapshot)?;
    }
    Ok(())
}

/// Returns how many were added. Those that were there already are left alone.
fn insert_transactions(conn: &Connection, transactions: &[Transaction]) -> Result<usize> {
    // One INSERT for all of them, by way of a temporary table. A row at
    // a time takes 2 ms each, and can stop halfway. In a transaction
    // that also takes about 600 KB of memory per row.
    conn.execute_batch(
        "CREATE OR REPLACE TEMP TABLE new_transactions (
                    transaction_id VARCHAR, account_id VARCHAR, amount DOUBLE, description VARCHAR,
                    notes VARCHAR, transaction_date VARCHAR, posted_date VARCHAR, tags VARCHAR,
                    parent_transaction_id VARCHAR, created_at VARCHAR, updated_at VARCHAR,
                    csv_fingerprint VARCHAR, csv_batch_id VARCHAR, is_manual BOOLEAN,
                    tags_auto_applied BOOLEAN, sf_id VARCHAR, sf_posted BIGINT, sf_amount VARCHAR,
                    sf_description VARCHAR, sf_transacted_at BIGINT, sf_pending BOOLEAN,
                    sf_extra VARCHAR, lf_id VARCHAR, lf_account_id VARCHAR, lf_amount DOUBLE,
                    lf_currency VARCHAR, lf_date VARCHAR, lf_merchant VARCHAR,
                    lf_description VARCHAR, lf_is_pending BOOLEAN)",
    )?;
    let mut rows = conn.appender_to_catalog_and_db("new_transactions", "temp", "main")?;
    for tx in transactions {
        rows.append_row(params![
            tx.id.to_string(),
            tx.account_id.to_string(),
            tx.amount.to_string().parse::<f64>().unwrap_or(0.0),
            tx.description,
            tx.notes,
            tx.transaction_date.to_string(),
            tx.posted_date.to_string(),
            serde_json::to_string(&tx.tags)?,
            tx.parent_transaction_id,
            tx.created_at.to_rfc3339(),
            tx.updated_at.to_rfc3339(),
            tx.csv_fingerprint,
            tx.csv_batch_id,
            tx.is_manual,
            tx.tags_auto_applied,
            tx.sf_id,
            tx.sf_posted,
            tx.sf_amount,
            tx.sf_description,
            tx.sf_transacted_at,
            tx.sf_pending,
            tx.sf_extra.as_ref().map(|v| v.to_string()),
            tx.lf_id,
            tx.lf_account_id,
            tx.lf_amount
                .map(|d| d.to_string().parse::<f64>().unwrap_or(0.0)),
            tx.lf_currency,
            tx.lf_date.map(|d| d.to_string()),
            tx.lf_merchant,
            tx.lf_description,
            tx.lf_is_pending,
        ])?;
    }
    rows.flush()?;
    drop(rows);

    // external_ids isn't used anymore, but older versions read it.
    let count = conn.execute(
        "INSERT INTO sys_transactions BY NAME
                 SELECT * REPLACE (tags::JSON::VARCHAR[] AS tags), '{}' AS external_ids
                 FROM new_transactions
                 ON CONFLICT (transaction_id) DO NOTHING",
        [],
    )?;
    Ok(count)
}

/// Tags selected as `to_json(tags)::VARCHAR`. duckdb-rs can't read a VARCHAR[],
/// and its text form can't be taken apart: it doesn't quote every tag.
fn read_tags(row: &duckdb::Row, index: usize) -> duckdb::Result<Vec<String>> {
    let Some(json) = row.get::<_, Option<String>>(index)? else {
        return Ok(Vec::new());
    };
    let tags: Vec<Option<String>> = serde_json::from_str(&json).map_err(|e| {
        duckdb::Error::FromSqlConversionFailure(index, duckdb::types::Type::Text, Box::new(e))
    })?;
    Ok(tags
        .into_iter()
        .flatten()
        .filter(|t| !t.is_empty())
        .collect())
}

/// Ensure WAL is checkpointed before the connection is dropped.
/// This flushes all data to the main database file for consistency.
// Note: With per-operation locking, each write operation checkpoints before releasing
// the lock, so no explicit Drop checkpoint is needed. The WAL is always flushed.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn why_the_download_failed_is_clear() {
        let said = |text: &str| no_encryption_support(duckdb_says(text)).to_string();
        let offline = "IO Error: Failed to download extension \"httpfs\" at URL \"http://x\"\n\nFor more info, visit https://y (ERROR Could not establish connection)";
        assert!(said(offline).contains("that failed: Could not establish connection. Check"));
        let refused = "HTTP Error: Failed to download extension \"httpfs\" at URL \"http://x\" (HTTP 403)\nFor more info, visit https://y";
        assert!(said(refused).contains("that failed: HTTP 403. Check"));
        let folder = "IO Error: Failed to create directory \"/x/.duckdb\": Permission denied";
        assert!(said(folder).ends_with(folder));
    }

    fn duckdb_says(text: &str) -> duckdb::Error {
        duckdb::Error::DuckDBFailure(duckdb::ffi::Error::new(1), Some(text.to_string()))
    }

    #[test]
    fn check_key_accepts_only_what_can_open_the_database() {
        use crate::services::{BackupService, EncryptionService};
        const WRONG: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("treeline.duckdb");

        assert!(check_key(&path, None).is_ok(), "not created yet");
        std::fs::write(&path, "").unwrap();
        assert!(check_key(&path, Some(WRONG)).is_ok(), "still empty");
        std::fs::remove_file(&path).unwrap();

        let repo = DuckDbRepository::new(&path, None).unwrap();
        repo.ensure_schema().unwrap();
        assert!(check_key(&path, None).is_ok());
        assert!(check_key(&path, Some(WRONG)).is_err());

        let encryption = EncryptionService::new(dir.path().into(), path.clone());
        let backups = BackupService::new(dir.path().into(), "treeline.duckdb".into());
        encryption.encrypt("a password", &backups).unwrap();
        let key = encryption.derive_key_for_connection("a password").unwrap();
        assert!(check_key(&path, None).is_err());
        for _ in 0..2 {
            assert!(check_key(&path, Some(WRONG)).is_err());
            assert!(check_key(&path, Some(&key)).is_ok());
        }
    }

    // ==================== Read/write classification ====================

    /// Classify a SQL string the way the read-only path does: a parse error
    /// or a bare maintenance command (None) both mean "not an allowed read".
    fn is_read(sql: &str) -> bool {
        match parse_statements(sql) {
            Ok(Some(stmts)) => statements_are_read_only(&stmts),
            _ => false,
        }
    }

    #[test]
    fn classify_reads() {
        assert!(is_read("SELECT 1"));
        assert!(is_read("  -- comment\n  SELECT 1"));
        assert!(is_read("WITH x AS (SELECT 1) SELECT * FROM x"));
        assert!(is_read("EXPLAIN SELECT 1"));
        assert!(is_read("EXPLAIN INSERT INTO t VALUES (1)")); // plans only, no write
        assert!(is_read("DESCRIBE transactions"));
        assert!(is_read("SELECT content FROM read_text('x')")); // read stmt; blocked by the connection, not the gate
    }

    #[test]
    fn classify_writes() {
        assert!(!is_read("INSERT INTO t VALUES (1)"));
        assert!(!is_read("UPDATE t SET a = 1"));
        assert!(!is_read("DELETE FROM t"));
        assert!(!is_read("CREATE TABLE memory.evil AS SELECT 1"));
        assert!(!is_read("COPY (SELECT 1) TO 'x.csv'"));
        assert!(!is_read("ATTACH 'other.db' AS o"));
        assert!(!is_read("INSTALL httpfs"));
        assert!(!is_read("LOAD httpfs"));
        assert!(!is_read("SET enable_external_access = true"));
        assert!(!is_read("PRAGMA database_list"));
    }

    #[test]
    fn classify_explain_analyze_runs_inner_statement() {
        // EXPLAIN ANALYZE executes its inner statement, so a write inner
        // must NOT be classified as read-only (finding 4).
        assert!(is_read("EXPLAIN ANALYZE SELECT 1"));
        assert!(!is_read("EXPLAIN ANALYZE INSERT INTO t VALUES (1)"));
        assert!(!is_read("EXPLAIN ANALYZE DELETE FROM t"));
    }

    #[test]
    fn classify_rejects_statement_hidden_behind_maintenance_prefix() {
        // A bare CHECKPOINT/VACUUM parses as None (write-shaped, not a read).
        assert!(!is_read("CHECKPOINT"));
        assert!(!is_read("VACUUM"));
        // But a second statement must never ride along unparsed (finding 3):
        // these fail to parse and error out rather than being skipped.
        assert!(parse_statements("CHECKPOINT ; CREATE TABLE evil (a int)").is_err());
        assert!(parse_statements("CHECKPOINT; COPY (SELECT 1) TO 'x'").is_err());
        assert!(!is_read("CHECKPOINT ; CREATE TABLE evil (a int)"));
    }

    #[test]
    fn classify_rejects_multi_statement_mixes() {
        assert!(!is_read("SELECT 1; INSERT INTO t VALUES (1)"));
    }

    // ==================== Valid SQL Tests ====================

    #[test]
    fn test_valid_select() {
        assert!(parse_statements("SELECT * FROM transactions").is_ok());
    }

    #[test]
    fn test_valid_select_with_limit() {
        assert!(parse_statements("SELECT * FROM transactions LIMIT 10").is_ok());
    }

    #[test]
    fn test_valid_select_with_where() {
        assert!(parse_statements("SELECT * FROM transactions WHERE amount > 100").is_ok());
    }

    #[test]
    fn test_valid_select_with_join() {
        assert!(parse_statements(
            "SELECT t.*, a.name FROM transactions t JOIN accounts a ON t.account_id = a.id"
        )
        .is_ok());
    }

    #[test]
    fn test_valid_insert() {
        assert!(
            parse_statements("INSERT INTO transactions (id, amount) VALUES ('abc', 100)").is_ok()
        );
    }

    #[test]
    fn test_valid_update() {
        assert!(parse_statements("UPDATE transactions SET amount = 200 WHERE id = 'abc'").is_ok());
    }

    #[test]
    fn test_valid_delete() {
        assert!(parse_statements("DELETE FROM transactions WHERE id = 'abc'").is_ok());
    }

    #[test]
    fn test_valid_cte() {
        assert!(parse_statements(
            "WITH monthly AS (SELECT * FROM transactions) SELECT * FROM monthly"
        )
        .is_ok());
    }

    #[test]
    fn test_valid_subquery() {
        assert!(parse_statements(
            "SELECT * FROM transactions WHERE account_id IN (SELECT id FROM accounts)"
        )
        .is_ok());
    }

    #[test]
    fn test_valid_aggregate() {
        assert!(parse_statements(
            "SELECT account_id, SUM(amount) FROM transactions GROUP BY account_id HAVING SUM(amount) > 1000"
        ).is_ok());
    }

    // ==================== Missing Space Errors ====================
    // These are the original crash cases on Windows

    #[test]
    fn test_missing_space_before_limit() {
        let result = parse_statements("SELECT * FROM transactionsLIMIT 10");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(!err.contains("sql parser error:")); // Verify cleanup worked
        assert!(err.contains("Expected")); // Should have meaningful error
    }

    #[test]
    fn test_missing_space_before_where() {
        let result = parse_statements("SELECT * FROM transactionsWHERE amount > 100");
        assert!(result.is_err());
    }

    #[test]
    fn test_missing_space_before_order() {
        let result = parse_statements("SELECT * FROM transactionsORDER BY date");
        assert!(result.is_err());
    }

    #[test]
    fn test_missing_space_before_group() {
        let result =
            parse_statements("SELECT account_id, COUNT(*) FROM transactionsGROUP BY account_id");
        assert!(result.is_err());
    }

    #[test]
    fn test_missing_space_after_select() {
        // SELECT* is actually valid - * is parsed as "all columns"
        let result = parse_statements("SELECT* FROM transactions");
        assert!(result.is_ok());
    }

    // ==================== Syntax Errors ====================

    #[test]
    fn test_unclosed_parenthesis() {
        let result = parse_statements("SELECT * FROM transactions WHERE (amount > 100");
        assert!(result.is_err());
    }

    #[test]
    fn test_unclosed_string() {
        let result = parse_statements("SELECT * FROM transactions WHERE name = 'test");
        assert!(result.is_err());
    }

    #[test]
    fn test_missing_from() {
        let result = parse_statements("SELECT * transactions");
        assert!(result.is_err());
    }

    #[test]
    fn test_missing_table_name() {
        let result = parse_statements("SELECT * FROM");
        assert!(result.is_err());
    }

    #[test]
    fn test_double_where() {
        let result = parse_statements("SELECT * FROM transactions WHERE WHERE amount > 100");
        assert!(result.is_err());
    }

    #[test]
    fn test_invalid_operator() {
        // >> is actually valid (bitshift), use something truly invalid
        let result = parse_statements("SELECT * FROM transactions WHERE amount <> > 100");
        assert!(result.is_err());
    }

    #[test]
    fn test_typo_in_keyword() {
        let result = parse_statements("SELEC * FROM transactions");
        assert!(result.is_err());
    }

    #[test]
    fn test_missing_values_keyword() {
        let result = parse_statements("INSERT INTO transactions (id) ('abc')");
        assert!(result.is_err());
    }

    #[test]
    fn test_missing_set_keyword() {
        let result = parse_statements("UPDATE transactions amount = 100");
        assert!(result.is_err());
    }

    // ==================== Edge Cases ====================

    #[test]
    fn test_empty_query() {
        // Empty string parses as valid (zero statements) in sqlparser
        // DuckDB will reject this at execution time, which is fine
        let result = parse_statements("");
        assert!(result.is_ok());
    }

    #[test]
    fn test_whitespace_only() {
        // Whitespace-only parses as valid (zero statements)
        let result = parse_statements("   ");
        assert!(result.is_ok());
    }

    #[test]
    fn test_just_semicolon() {
        // Semicolon alone is valid (empty statement)
        let result = parse_statements(";");
        assert!(result.is_ok());
    }

    #[test]
    fn test_random_text() {
        let result = parse_statements("hello world this is not sql");
        assert!(result.is_err());
    }

    #[test]
    fn test_partial_statement() {
        let result = parse_statements("SELECT");
        assert!(result.is_err());
    }

    #[test]
    fn test_multiple_statements_valid() {
        // Multiple statements should be valid
        assert!(parse_statements("SELECT 1; SELECT 2;").is_ok());
    }

    #[test]
    fn test_comment_only() {
        // Comments alone are valid (zero statements after parsing)
        let result = parse_statements("-- this is a comment");
        assert!(result.is_ok());
    }

    #[test]
    fn test_unbalanced_quotes() {
        let result = parse_statements("SELECT * FROM t WHERE x = 'abc");
        assert!(result.is_err());
    }

    #[test]
    fn test_missing_closing_paren() {
        let result = parse_statements("SELECT * FROM t WHERE (x = 1 AND y = 2");
        assert!(result.is_err());
    }

    // ==================== Error Message Format ====================

    #[test]
    fn test_error_message_format() {
        let result = parse_statements("SELECT * FROM transactionsLIMIT 10");
        let err = result.unwrap_err().to_string();

        // Should NOT contain the redundant "sql parser error:" prefix
        assert!(!err.contains("sql parser error:"), "Error was: {}", err);

        // Should have meaningful content
        assert!(err.contains("Expected"), "Error was: {}", err);
    }

    #[test]
    fn test_error_contains_location_info() {
        let result = parse_statements("SELECT * FROM transactionsLIMIT 10");
        let err = result.unwrap_err().to_string();

        // Should contain line/column info
        assert!(
            err.contains("Line:") || err.contains("line"),
            "Error was: {}",
            err
        );
    }

    // ==================== DuckDB-specific Commands ====================
    // These commands are valid in DuckDB but not recognized by sqlparser's DuckDbDialect.
    // We skip validation for these to allow them through.

    #[test]
    fn test_checkpoint_command() {
        // CHECKPOINT is a valid DuckDB command to force WAL flush
        // sqlparser doesn't recognize it, so we skip validation for this command
        assert!(parse_statements("CHECKPOINT").is_ok());
    }

    #[test]
    fn test_checkpoint_command_lowercase() {
        assert!(parse_statements("checkpoint").is_ok());
    }

    #[test]
    fn test_vacuum_command() {
        // VACUUM is a valid DuckDB command to reclaim space
        // sqlparser doesn't recognize it, so we skip validation for this command
        assert!(parse_statements("VACUUM").is_ok());
    }

    #[test]
    fn test_vacuum_command_lowercase() {
        assert!(parse_statements("vacuum").is_ok());
    }
}
