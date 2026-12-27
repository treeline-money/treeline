//! Treeline can be stopped after a change was saved, but before DuckDB put it in the
//! database file: a crash, or the power goes off. The next one that opens the database
//! has to bring back all of it, also what the indexes know. Those decide whether a bank
//! sync adds a transaction again.

use std::collections::HashSet;
use std::path::PathBuf;

use duckdb::Connection;
use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::services::hub::SyncBundle;
use treeline_core::services::BackupService;

const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

struct Treeline {
    _dir: TempDir,
    path: PathBuf,
    key: Option<&'static str>,
}

impl Treeline {
    fn new(key: Option<&'static str>) -> Self {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("treeline.duckdb");
        let treeline = Self {
            _dir: dir,
            path,
            key,
        };
        treeline.open().ensure_schema().unwrap();
        treeline
            .open()
            .execute_sql(
                "INSERT INTO sys_accounts (account_id, name) VALUES (uuid(), 'Checking');
                 INSERT INTO sys_transactions (transaction_id, account_id, amount, transaction_date, posted_date, sf_id)
                 SELECT uuid(), account_id, 1, '2026-01-01', '2026-01-01', 'old' || i FROM sys_accounts, range(50) r(i)",
            )
            .unwrap();
        treeline
    }

    fn open(&self) -> DuckDbRepository {
        DuckDbRepository::new(&self.path, self.key).unwrap()
    }

    /// Without anything Treeline does when it opens a database
    fn duckdb(&self) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        let path = self.path.display();
        match self.key {
            Some(key) => conn.execute_batch(&format!(
                "LOAD httpfs; ATTACH '{path}' AS db (ENCRYPTION_KEY '{key}')"
            )),
            None => conn.execute_batch(&format!("ATTACH '{path}' AS db")),
        }
        .unwrap();
        conn.execute_batch("USE db").unwrap();
        conn
    }

    /// Get a new transaction from the bank and change an older one, and stop right then.
    fn is_stopped(&self) {
        let conn = self.duckdb();
        conn.execute_batch(
            "PRAGMA disable_checkpoint_on_shutdown;
             INSERT INTO sys_transactions (transaction_id, account_id, amount, transaction_date, posted_date, sf_id)
             SELECT uuid(), account_id, 2, '2026-01-02', '2026-01-02', 'new' FROM sys_accounts;
             UPDATE sys_transactions SET tags = ['food'] WHERE sf_id = 'old7'",
        )
        .unwrap();
        drop(conn);
        let wal = self.path.with_extension("duckdb.wal");
        assert!(wal.metadata().unwrap().len() > 0, "nothing was unfinished");
    }

    /// Which of them a bank sync finds
    fn found(&self) -> HashSet<String> {
        let ids = ["new", "old7", "old8"].map(String::from);
        self.open().get_existing_sf_ids(&ids).unwrap()
    }
}

#[test]
fn a_transaction_that_was_just_saved_isnt_added_again() {
    for key in [None, Some(KEY)] {
        let treeline = Treeline::new(key);
        treeline.is_stopped();
        assert_eq!(treeline.found().len(), 3, "encrypted: {}", key.is_some());
    }
}

#[test]
fn an_index_with_something_missing_is_made_again_once() {
    let treeline = Treeline::new(None);
    let indexes = "SELECT count(*) FROM duckdb_indexes()";
    let count = || treeline.open().execute_query(indexes).unwrap().rows[0][0].clone();
    let before = count();
    treeline.is_stopped();
    // What older versions did
    drop(treeline.duckdb());
    assert_eq!(treeline.found(), HashSet::from(["old8".to_string()]));

    let forget = "DELETE FROM sys_migrations WHERE migration_name = '022_rebuild_indexes.sql'";
    treeline.open().execute_sql(forget).unwrap();
    treeline.open().ensure_schema().unwrap();
    assert_eq!(treeline.found().len(), 3);
    assert_eq!(count(), before);
}

/// DuckDB doesn't notice that they belong to another database.
#[test]
fn unfinished_changes_dont_end_up_in_the_database_that_replaces_it() {
    let (treeline, other) = (Treeline::new(None), Treeline::new(None));
    let folder = |t: &Treeline| t.path.parent().unwrap().to_path_buf();
    let backups = BackupService::new(folder(&treeline), "treeline.duckdb".into());
    let backup = backups.create(None).unwrap();

    treeline.is_stopped();
    backups.restore(&backup.name).unwrap();
    assert_eq!(treeline.found().len(), 2, "after restoring a backup");

    treeline.is_stopped();
    let bundle = SyncBundle::create(&folder(&other)).unwrap();
    SyncBundle::extract(&bundle, &folder(&treeline)).unwrap();
    assert_eq!(treeline.found().len(), 2, "after getting the hub's data");
}
