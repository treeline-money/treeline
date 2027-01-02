//! DuckDB can be stopped halfway through writing over something it still needs: the power
//! goes off, or somebody kills the program. The next one that opens the database has to
//! find everything that was saved before. See `adapters/undo.rs`.

use std::fs;
use std::path::PathBuf;

use duckdb::Connection;
use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::services::hub::SyncBundle;
use treeline_core::services::{BackupService, EncryptionService};

const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const HEADERS: usize = 3 * 4096;
const BLOCK: usize = 256 * 1024;

struct Treeline {
    dir: TempDir,
    path: PathBuf,
    key: Option<&'static str>,
}

impl Treeline {
    fn new(key: Option<&'static str>) -> Self {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("treeline.duckdb");
        let treeline = Self { dir, path, key };
        treeline.open().ensure_schema().unwrap();
        treeline.save("INSERT INTO sys_accounts (account_id, name) VALUES (uuid(), 'Checking')");
        treeline.save(&add(0, 3000));
        treeline
    }

    /// Another one, with this database file
    fn with(file: &[u8], key: Option<&'static str>) -> Self {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("treeline.duckdb");
        fs::write(&path, file).unwrap();
        Self { dir, path, key }
    }

    fn open(&self) -> DuckDbRepository {
        DuckDbRepository::new(&self.path, self.key).unwrap()
    }

    fn save(&self, sql: &str) {
        self.open().execute_sql(sql).unwrap();
    }

    fn undo(&self) -> PathBuf {
        self.path.with_extension("duckdb.undo")
    }

    fn trial(&self) -> PathBuf {
        self.path.with_extension("duckdb.trial")
    }

    fn file(&self) -> Vec<u8> {
        fs::read(&self.path).unwrap()
    }

    /// Without anything Treeline does when it opens a database
    fn duckdb(&self) -> Connection {
        self.attach("").unwrap()
    }

    fn attach(&self, options: &str) -> Result<Connection, duckdb::Error> {
        let conn = Connection::open_in_memory()?;
        if self.key.is_some() {
            conn.execute_batch("LOAD httpfs")?;
        }
        let key = self.key.map(|key| format!("ENCRYPTION_KEY '{key}'"));
        let options = key.as_deref().into_iter().chain([options]);
        let options: Vec<_> = options.filter(|option| !option.is_empty()).collect();
        let options = match options.join(", ") {
            none if none.is_empty() => none,
            options => format!("({options})"),
        };
        let path = self.path.display();
        conn.execute_batch(&format!("ATTACH '{path}' AS db {options}; USE db"))?;
        Ok(conn)
    }

    /// Everything that's in the database, or what DuckDB says about not being able to
    /// read it. That's a copy: on Windows, it keeps a file open after failing to open it.
    fn contents(&self) -> Result<Vec<String>, duckdb::Error> {
        let copy = Treeline::with(&self.file(), self.key);
        if let Ok(changes) = fs::read(self.path.with_extension("duckdb.wal")) {
            fs::write(copy.path.with_extension("duckdb.wal"), changes).unwrap();
        }
        let conn = copy.attach("READ_ONLY")?;
        let mut tables = conn.prepare(
            "SELECT schema_name || '.' || table_name FROM duckdb_tables()
             WHERE database_name = 'db' ORDER BY 1",
        )?;
        let tables = tables
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        tables
            .iter()
            .map(|table| {
                let all = format!("SELECT '{table}: ' || count(*) || ' ' || coalesce(bit_xor(hash(t)), 0) FROM {table} t");
                conn.query_row(&all, [], |row| row.get(0))
            })
            .collect()
    }
}

fn add(from: usize, count: usize) -> String {
    format!(
        "INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date, sf_id)
         SELECT uuid(), account_id, i, 'Shop ' || i, '2026-01-01', '2026-01-01', 'sf' || i
         FROM sys_accounts, range({from}, {from} + {count}) r(i)"
    )
}

/// All kinds of saves, small and large
fn saves() -> Vec<String> {
    let mut saves = vec![];
    for i in 0..3 {
        saves.push(add(10_000 + i * 10, 5));
        saves.push(format!(
            "UPDATE sys_transactions SET tags = ['food'] WHERE amount % 7 = {i}"
        ));
        saves.push(format!(
            "CREATE TABLE plugin_{i} (id INTEGER, name VARCHAR)"
        ));
        saves.push(format!(
            "DELETE FROM sys_transactions WHERE amount % 100 = {i}"
        ));
    }
    saves.push(add(20_000, 40_000));
    saves.push(add(70_000, 3));
    saves.push("ALTER TABLE plugin_1 ADD COLUMN amount DECIMAL(15,2)".into());
    saves.push("DROP TABLE plugin_2".into());
    saves
}

/// Where the blocks are that a save wrote over
fn written_over(before: &[u8], after: &[u8]) -> Vec<usize> {
    let end = before.len().min(after.len());
    let blocks = (HEADERS..end).step_by(BLOCK);
    let blocks = blocks.filter(|at| at + BLOCK <= end);
    blocks
        .filter(|at| before[*at..at + BLOCK] != after[*at..at + BLOCK])
        .collect()
}

/// Every way in which a save is cut off here. The new header isn't there yet: that's the
/// last thing DuckDB writes, when it's certain that all the rest is there.
fn halves(before: &[u8], after: &[u8], random: &mut impl FnMut() -> u64) -> Vec<Vec<u8>> {
    let blocks = written_over(before, after);
    let mut halves = vec![];
    // Somebody kills the program. The blocks before this one are complete.
    for (i, at) in blocks.iter().enumerate() {
        let mut half = before.to_vec();
        for at in &blocks[..i] {
            half[*at..at + BLOCK].copy_from_slice(&after[*at..at + BLOCK]);
        }
        let end = at + (1 + i * 7 % 63) * 4096;
        half[*at..end].copy_from_slice(&after[*at..end]);
        halves.push(half);
    }
    // The power goes off. Then it can be any part of all of them.
    for _ in 0..4 {
        let mut half = before.to_vec();
        for page in blocks.iter().flat_map(|at| (*at..at + BLOCK).step_by(4096)) {
            if random().is_multiple_of(2) {
                half[page..page + 4096].copy_from_slice(&after[page..page + 4096]);
            }
        }
        halves.push(half);
    }
    halves
}

#[test]
fn a_save_that_was_cut_off_halfway_is_undone() {
    let cut_off_with = |key: Option<&'static str>| {
        let mut state = 1u64;
        let mut random = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            state >> 40
        };
        let treeline = Treeline::new(key);
        let (mut cut_off, mut unreadable) = (0, 0);
        for save in saves() {
            let (before, undo) = (treeline.file(), fs::read(treeline.undo()).unwrap());
            let contents = treeline.contents().unwrap();
            treeline.save(&save);
            let (after, new_undo) = (treeline.file(), fs::read(treeline.undo()).unwrap());

            for half in halves(&before, &after, &mut random) {
                fs::write(&treeline.path, &half).unwrap();
                fs::write(treeline.undo(), &undo).unwrap();
                cut_off += 1;
                // On Windows, the copies of those can't be removed.
                if unreadable < 30 {
                    unreadable += treeline.contents().is_err() as usize;
                }
                drop(treeline.open());
                assert_eq!(treeline.contents().unwrap(), contents, "{save}");
            }

            // It got to the end, but was stopped before there was a new copy.
            fs::write(&treeline.path, &after).unwrap();
            drop(treeline.open());
            assert!(
                treeline.file() == after,
                "{save}: undone after it was complete"
            );
            fs::write(treeline.undo(), &new_undo).unwrap();
        }
        println!("password: {}, {cut_off} cut off", key.is_some());
        assert_eq!(unreadable, 30, "this doesn't test anything anymore");
    };
    std::thread::scope(|threads| {
        threads.spawn(|| cut_off_with(None));
        threads.spawn(|| cut_off_with(Some(KEY)));
    });
}

/// What it was going to save was already safe, in the `.wal` file.
#[test]
fn what_a_save_was_about_isnt_lost_with_it() {
    for key in [None, Some(KEY)] {
        let treeline = Treeline::new(key);
        let (before, undo) = (treeline.file(), fs::read(treeline.undo()).unwrap());
        let wal = treeline.path.with_extension("duckdb.wal");
        let change = "UPDATE sys_transactions SET notes = 'saved' WHERE amount < 1000";
        let conn = treeline.duckdb();
        conn.execute_batch(&format!("PRAGMA disable_checkpoint_on_shutdown; {change}"))
            .unwrap();
        drop(conn);
        let changes = fs::read(&wal).unwrap();
        drop(treeline.open());
        let (after, contents) = (treeline.file(), treeline.contents().unwrap());

        for half in halves(&before, &after, &mut || 3) {
            fs::write(&treeline.path, half).unwrap();
            fs::write(treeline.undo(), &undo).unwrap();
            fs::write(&wal, &changes).unwrap();
            // Somebody who only reads can be first.
            let repo = treeline.open();
            let saved = "SELECT count(*) FROM sys_transactions WHERE notes = 'saved'";
            assert_eq!(repo.execute_query_readonly(saved).unwrap().rows[0][0], 1000);
            assert_eq!(treeline.contents().unwrap(), contents);
            treeline.save(&add(50_000, 1));
        }
    }
}

/// Whoever sends the file to a hub doesn't open it.
#[test]
fn a_half_save_isnt_sent_to_a_hub() {
    let treeline = Treeline::new(None);
    let (before, undo) = (treeline.file(), fs::read(treeline.undo()).unwrap());
    treeline.save(&add(10_000, 5));
    let half = halves(&before, &treeline.file(), &mut || 1).remove(0);
    fs::write(&treeline.path, &half).unwrap();
    fs::write(treeline.undo(), undo).unwrap();
    assert!(before != half);

    let bundle = SyncBundle::create(treeline.dir.path()).unwrap();
    let hub = TempDir::new().unwrap();
    SyncBundle::extract(&bundle, hub.path()).unwrap();
    assert!(fs::read(hub.path().join("treeline.duckdb")).unwrap() == before);
}

/// Without a password, databases can look the same from the outside: made in the same
/// way, but with other things in them. Somebody can put another one here by hand.
#[test]
fn nothing_is_put_in_another_database() {
    for key in [None, Some(KEY)] {
        let (one, other) = (Treeline::new(key), Treeline::new(key));
        let same = one.file()[..HEADERS] == other.file()[..HEADERS];
        assert_eq!(same, key.is_none(), "this doesn't test anything anymore");

        let (file, contents) = (other.file(), other.contents().unwrap());
        fs::write(&one.path, &file).unwrap();
        drop(one.open());
        assert!(one.file() == file);
        one.save("CREATE TABLE more (id INTEGER)");
        one.save("DROP TABLE more");
        assert_eq!(one.contents().unwrap(), contents);
    }
}

#[test]
fn a_damaged_copy_isnt_used() {
    let treeline = Treeline::new(None);
    let undo = fs::read(treeline.undo()).unwrap();
    let before = treeline.file();
    treeline.save(&add(10_000, 5));
    let after = treeline.file();
    let is_unreadable = |half: &Vec<u8>| {
        fs::write(&treeline.path, half).unwrap();
        treeline.contents().is_err()
    };
    let mut halves = halves(&before, &after, &mut || 1).into_iter();
    let half = halves.find(is_unreadable).unwrap();

    let mut changed = undo.clone();
    *changed.last_mut().unwrap() ^= 1;
    let mut no_blocks = undo.clone();
    no_blocks.truncate(40 + HEADERS);
    let short = undo[..undo.len() - 1000].to_vec();
    for damaged in [vec![], b"x".to_vec(), short, no_blocks, changed] {
        let treeline = Treeline::with(&half, None);
        fs::write(treeline.undo(), damaged).unwrap();
        // This only takes the lock.
        SyncBundle::create(treeline.dir.path()).unwrap();
        assert!(treeline.file() == half);
        assert!(DuckDbRepository::new(&treeline.path, None).is_err());
    }
    // Whatever it is, it's never in the way.
    fs::write(&treeline.path, &after).unwrap();
    fs::remove_file(treeline.undo()).unwrap();
    fs::create_dir(treeline.undo()).unwrap();
    treeline.save(&add(20_000, 5));
    fs::remove_dir(treeline.undo()).unwrap();
    // A good database opens all the same, and gets a good copy with the next save.
    fs::write(&treeline.path, &after).unwrap();
    treeline.save(&add(10_005, 5));
    assert!(fs::read(treeline.undo()).unwrap()[40..40 + HEADERS] == treeline.file()[..HEADERS]);
}

/// Older versions don't know about the copy, and it's not there after an update.
#[test]
fn a_copy_that_isnt_from_the_last_save_is_made_again() {
    for key in [None, Some(KEY)] {
        let treeline = Treeline::new(key);
        for older in [true, false] {
            if older {
                treeline.duckdb().execute_batch(&add(10_000, 5)).unwrap();
            } else {
                fs::remove_file(treeline.undo()).unwrap();
            }
            let (before, contents) = (treeline.file(), treeline.contents().unwrap());

            // It has to be there before the save starts. This one looks at that itself.
            let copy = treeline.undo().display().to_string();
            treeline.save(&format!(
                "CREATE OR REPLACE TABLE seen AS SELECT content FROM read_blob('{copy}')"
            ));
            let seen = "SELECT content FROM seen";
            let undo: Vec<u8> = treeline
                .duckdb()
                .query_row(seen, [], |row| row.get(0))
                .expect("there's no copy during the save");
            for half in halves(&before, &treeline.file(), &mut || 1) {
                fs::write(&treeline.path, half).unwrap();
                fs::write(treeline.undo(), &undo).unwrap();
                drop(treeline.open());
                assert_eq!(treeline.contents().unwrap(), contents);
            }
        }
    }
}

/// A second one would write over blocks that there's no copy of.
#[test]
fn a_large_save_is_one_save() {
    let treeline = Treeline::new(None);
    let iteration = || {
        let file = treeline.file();
        let header = |at: usize| u64::from_le_bytes(file[at + 8..at + 16].try_into().unwrap());
        header(4096).max(header(8192))
    };
    let before = iteration();
    let large = add(100_000, 100_000);
    treeline.save(&format!(
        "{large}; {}; {}",
        add(300_000, 5),
        add(400_000, 200_000)
    ));
    assert_eq!(iteration(), before + 1);
    treeline.save("DELETE FROM sys_transactions WHERE amount = -1");
    assert_eq!(iteration(), before + 1, "nothing changed");
}

/// Without a password, everybody can read what's in there about the tables.
#[test]
fn the_copy_goes_with_the_database_it_belongs_to() {
    let treeline = Treeline::new(None);
    let folder = treeline.dir.path().to_path_buf();
    let backups = BackupService::new(folder.clone(), "treeline.duckdb".into());
    let backup = backups.create(None).unwrap();
    // None is fine too: the next save makes one.
    let fits = || {
        let (undo, file) = (
            fs::read(treeline.undo()).unwrap_or_default(),
            treeline.file(),
        );
        let blocks = undo.get(40 + HEADERS..).unwrap_or_default();
        blocks.chunks(16 + BLOCK).all(|block| {
            let id = u64::from_le_bytes(block[..8].try_into().unwrap()) as usize;
            file[HEADERS + id * BLOCK..][..BLOCK] == block[16..]
        })
    };

    treeline.save(&add(10_000, 5));
    assert!(treeline.undo().exists() && fits());
    backups.restore(&backup.name).unwrap();
    assert!(fits(), "after restoring a backup");

    treeline.save(&add(10_000, 5));
    treeline.open().compact().unwrap();
    assert!(fits(), "after compacting");

    treeline.save(&add(10_005, 5));
    assert!(treeline.undo().exists() && fits());
    // On Windows, that can still be there if something was damaged before.
    let left_over = || {
        fs::create_dir(treeline.trial()).unwrap();
        fs::write(treeline.trial().join("treeline.duckdb"), treeline.file()).unwrap();
    };
    left_over();
    treeline.save(&add(10_010, 5));
    assert!(!treeline.trial().exists());
    left_over();
    let encryption = EncryptionService::new(folder, treeline.path.clone());
    let readable = || {
        let files = fs::read_dir(treeline.dir.path()).unwrap().flatten();
        let files = files.filter(|file| file.path().is_file());
        let files = files.filter(|file| {
            let contents = fs::read(file.path()).unwrap();
            contents.windows(10).any(|text| text == b"account_id")
        });
        files.map(|file| file.file_name()).collect::<Vec<_>>()
    };
    assert_eq!(readable().len(), 2, "the database and the copy");
    encryption.encrypt("secret", &backups).unwrap();
    assert_eq!(readable().len(), 0);
    assert!(!treeline.trial().exists());
}

/// It makes a new file. If that was cut off, the next one starts again.
#[test]
fn compacting_again_after_it_was_cut_off() {
    for key in [None, Some(KEY)] {
        let (treeline, other) = (Treeline::new(key), Treeline::new(key));
        let conn = other.duckdb();
        let change = "PRAGMA disable_checkpoint_on_shutdown; CREATE TABLE left_over (i INTEGER)";
        conn.execute_batch(change).unwrap();
        drop(conn);
        let new = |end: &str| treeline.path.with_extension(format!("duckdb.tmp{end}"));
        fs::copy(&other.path, new("")).unwrap();
        fs::copy(other.path.with_extension("duckdb.wal"), new(".wal")).unwrap();

        let contents = treeline.contents().unwrap();
        treeline.open().compact().unwrap();
        assert_eq!(treeline.contents().unwrap(), contents);
        let names = fs::read_dir(treeline.dir.path()).unwrap().flatten();
        let names = names.map(|file| file.file_name().into_string().unwrap());
        assert_eq!(names.filter(|name| name.contains("tmp")).count(), 0);
    }
}

/// The change goes in the `.wal` file first. If the power goes off during that, any part
/// of it can be missing. DuckDB only expects that of the end.
/// DuckDB itself can't open a database if a change to a table's columns is still next to it:
/// an update of Treeline or a plugin that was cut off.
#[test]
fn a_changed_table_thats_still_next_to_the_database_isnt_lost() {
    for key in [None, Some(KEY)] {
        let treeline = Treeline::new(key);
        treeline.save("CREATE SCHEMA plugin_a; CREATE TABLE plugin_a.goals (id INTEGER)");
        let conn = treeline.duckdb();
        conn.execute_batch(
            "PRAGMA disable_checkpoint_on_shutdown;
             ALTER TABLE plugin_a.goals ADD COLUMN currency VARCHAR DEFAULT 'EUR';
             INSERT INTO plugin_a.goals VALUES (1, 'BRL');
             ALTER TABLE sys_accounts ADD COLUMN extra VARCHAR",
        )
        .unwrap();
        drop(conn);
        let journal = treeline.path.with_extension("duckdb.wal");
        assert!(journal.exists());

        let with_it = fs::read(&journal).unwrap();
        let database = treeline.file();
        // Reading, writing and compacting each have to manage it.
        for how in ["read", "write", "compact"] {
            fs::write(&treeline.path, &database).unwrap();
            fs::write(&journal, &with_it).unwrap();
            let repo = treeline.open();
            match how {
                "read" => {}
                "write" => drop(repo.execute_sql("UPDATE sys_accounts SET extra = 'x'")),
                _ => repo.compact().unwrap(),
            }
            let goals = repo.execute_query("SELECT id, currency FROM plugin_a.goals");
            assert_eq!(
                goals.unwrap().rows,
                [[serde_json::json!(1), serde_json::json!("BRL")]],
                "{how}"
            );
            let all =
                "SELECT count(*), (SELECT count(extra) FROM sys_accounts) FROM sys_transactions";
            let extra = i64::from(how == "write");
            assert_eq!(
                repo.execute_query(all).unwrap().rows,
                [[serde_json::json!(3000), serde_json::json!(extra)]],
                "{how}"
            );
            assert!(!journal.exists(), "{how}");
        }
    }
}

#[test]
fn a_change_that_was_only_partly_written_down_is_dropped() {
    for key in [None, Some(KEY)] {
        let treeline = Treeline::new(key);
        let before = treeline.file();
        let wal = treeline.path.with_extension("duckdb.wal");
        // Each of these is complete by itself.
        let mut complete = vec![treeline.contents().unwrap()];
        for change in [
            add(10_000, 20),
            "CREATE TABLE more AS SELECT i, md5(i::VARCHAR) AS x FROM range(3000) t(i)".into(),
            add(10_020, 200),
        ] {
            let conn = treeline.duckdb();
            let change = format!("PRAGMA disable_checkpoint_on_shutdown; {change}");
            conn.execute_batch(&change).unwrap();
            drop(conn);
            complete.push(treeline.contents().unwrap());
        }
        let written = fs::read(&wal).unwrap();

        let mut unreadable = 0;
        for page in (0..written.len()).step_by(3 * 4096) {
            for missing in [page..page + 4096, page..written.len()] {
                let mut partly = written.clone();
                partly[missing.start..missing.end.min(written.len())].fill(0);
                let treeline = Treeline::with(&before, key);
                fs::write(treeline.path.with_extension("duckdb.wal"), partly).unwrap();
                if unreadable < 10 {
                    unreadable += treeline.contents().is_err() as usize;
                }
                let repo = treeline.open();
                repo.execute_query_readonly("SELECT count(*) FROM sys_transactions")
                    .unwrap();
                assert!(complete.contains(&treeline.contents().unwrap()));
                treeline.save(&add(50_000, 1));
                assert!(cfg!(windows) || !treeline.trial().exists());
            }
        }
        assert_eq!(unreadable, 10, "this doesn't test anything anymore");
    }
}
