//! A preview says what a write would do. Whatever the SQL is, the real database stays
//! exactly as it is.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;

struct Data {
    dir: TempDir,
    repo: DuckDbRepository,
    /// What DuckDB calls the database
    name: &'static str,
}

const KEY: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

fn data(key: Option<&str>) -> Data {
    let dir = TempDir::new().unwrap();
    let repo = DuckDbRepository::new(&dir.path().join("treeline.duckdb"), key).unwrap();
    repo.ensure_schema().unwrap();
    repo.execute_sql("CREATE TABLE notes AS SELECT i AS id, 'x' AS body FROM range(10) t(i)")
        .unwrap();
    let name = if key.is_some() { "main_db" } else { "treeline" };
    Data { dir, repo, name }
}

impl Data {
    fn preview(&self, sql: &str) -> Result<i64, String> {
        let found = self.repo.preview_write(sql).map_err(|e| format!("{e:#}"))?;
        assert_eq!(found.columns, ["would_affect_rows"]);
        Ok(found.rows[0][0].as_i64().unwrap())
    }

    /// Every file, with what's in it and when it was last written to.
    fn files(&self) -> BTreeMap<PathBuf, (Vec<u8>, SystemTime)> {
        let files = std::fs::read_dir(self.dir.path()).unwrap().flatten();
        let files = files.filter(|f| f.file_name() != "treeline.duckdb.lock");
        files
            .map(|f| {
                let written = f.metadata().unwrap().modified().unwrap();
                (f.path(), (std::fs::read(f.path()).unwrap(), written))
            })
            .collect()
    }
}

#[test]
fn it_says_how_many_rows_and_changes_nothing() {
    for key in [None, Some(KEY)] {
        let data = data(key);
        let before = data.files();
        let qualified = format!("DELETE FROM {}.main.notes WHERE id < 4", data.name);
        for (sql, rows) in [
            ("UPDATE notes SET body = 'y' WHERE id >= 3", 7),
            ("DELETE FROM notes", 10),
            ("INSERT INTO notes SELECT id + 100, body FROM notes", 10),
            ("UPDATE notes SET body = 'y' WHERE id = 1000", 0),
            ("DROP TABLE notes", 0),
            ("CREATE TABLE other AS SELECT * FROM notes", 0),
            (&qualified, 4),
        ] {
            assert_eq!(data.preview(sql), Ok(rows), "{sql}");
            assert!(data.files() == before, "{sql} changed something");
        }
        // The real one does what the preview said.
        let sql = "UPDATE notes SET body = 'y' WHERE id >= 3";
        assert_eq!(data.repo.execute_sql(sql).unwrap().rows[0][0], 7);
        assert!(data.files() != before);
    }
}

#[test]
fn no_sql_gets_out_of_the_copy() {
    for key in [None, Some(KEY)] {
        let data = data(key);
        let before = data.files();
        let real = data.dir.path().join("treeline.duckdb");
        let path = |p: &Path| p.display().to_string().replace('\\', "/");
        let (real, out) = (path(&real), path(&data.dir.path().join("out")));
        let as_key = key.map_or(String::new(), |k| format!(" (ENCRYPTION_KEY '{k}')"));
        for sql in [
            // Its own transaction, to make it permanent
            "BEGIN; DELETE FROM notes; COMMIT".to_string(),
            "DELETE FROM notes; COMMIT".to_string(),
            format!("ATTACH '{real}' AS r{as_key}; DELETE FROM r.notes"),
            format!("ATTACH '{real}' AS r{as_key}"),
            format!("COPY notes TO '{out}.csv'"),
            format!("COPY notes TO '{real}'"),
            format!("EXPORT DATABASE '{out}'"),
            format!("INSERT INTO notes SELECT 1, content FROM read_text('{real}')"),
            "INSTALL spatial".to_string(),
            "SET enable_external_access = true".to_string(),
            "SELECT * FROM notes".to_string(),
            "DELETE FROM nothing_like_it".to_string(),
            "DELETE FROM".to_string(),
            String::new(),
        ] {
            let said = data.preview(&sql);
            assert!(said.is_err(), "{sql}: {said:?}");
            assert!(data.files() == before, "{sql} changed something");
        }
    }
}

#[test]
fn it_sees_what_isnt_in_the_database_file_yet() {
    for key in [None, Some(KEY)] {
        let data = data(key);
        // As if a program was stopped right after saving two more
        let path = data.dir.path().join("treeline.duckdb");
        let conn = duckdb::Connection::open_in_memory().unwrap();
        let as_key = key.map_or(String::new(), |k| format!(" (ENCRYPTION_KEY '{k}')"));
        if key.is_some() {
            conn.execute_batch("LOAD httpfs").unwrap();
        }
        conn.execute_batch(&format!(
            "SET checkpoint_threshold = '1TB'; PRAGMA disable_checkpoint_on_shutdown;
             ATTACH '{}' AS d{as_key}; INSERT INTO d.notes VALUES (10, 'z'), (11, 'z')",
            path.display()
        ))
        .unwrap();
        drop(conn);
        assert!(data.dir.path().join("treeline.duckdb.wal").exists());

        let before = data.files();
        assert_eq!(data.preview("DELETE FROM notes"), Ok(12));
        assert!(data.files() == before);
    }
}
