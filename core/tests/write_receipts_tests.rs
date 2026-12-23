//! query_write with an idempotency key runs each write at most once.

use std::sync::Arc;

use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;

fn repo() -> (TempDir, Arc<DuckDbRepository>) {
    let dir = TempDir::new().unwrap();
    let repo = Arc::new(DuckDbRepository::new(&dir.path().join("treeline.duckdb"), None).unwrap());
    repo.ensure_schema().unwrap();
    repo.execute_sql("CREATE TABLE notes (id INTEGER, body VARCHAR)")
        .unwrap();
    (dir, repo)
}

fn count(repo: &DuckDbRepository) -> i64 {
    let r = repo.execute_sql("SELECT count(*) FROM notes").unwrap();
    r.rows[0][0].as_i64().unwrap()
}

#[test]
fn retried_write_with_same_key_runs_once() {
    let (_d, repo) = repo();
    let sql = "INSERT INTO notes VALUES (1, 'hello')";
    let (first, replayed) = repo.execute_sql_idempotent(sql, "k-1").unwrap();
    assert!(!replayed);
    let (second, replayed) = repo.execute_sql_idempotent(sql, "k-1").unwrap();
    assert!(replayed);
    assert_eq!(first.rows, second.rows);
    assert_eq!(count(&repo), 1);
}

#[test]
fn different_keys_run_separately() {
    let (_d, repo) = repo();
    let sql = "INSERT INTO notes VALUES (1, 'hello')";
    repo.execute_sql_idempotent(sql, "a").unwrap();
    repo.execute_sql_idempotent(sql, "b").unwrap();
    assert_eq!(count(&repo), 2);
}

#[test]
fn reusing_a_key_for_different_sql_is_refused() {
    let (_d, repo) = repo();
    repo.execute_sql_idempotent("INSERT INTO notes VALUES (1, 'a')", "k")
        .unwrap();
    let err = repo
        .execute_sql_idempotent("INSERT INTO notes VALUES (2, 'b')", "k")
        .unwrap_err();
    assert!(err.to_string().contains("different query"));
    assert_eq!(count(&repo), 1);
}

#[test]
fn failed_write_leaves_no_receipt_and_can_be_retried() {
    let (_d, repo) = repo();
    let bad = "INSERT INTO no_such_table VALUES (1)";
    assert!(repo.execute_sql_idempotent(bad, "k").is_err());
    repo.execute_sql("CREATE TABLE no_such_table (x INTEGER)")
        .unwrap();
    let (_, replayed) = repo.execute_sql_idempotent(bad, "k").unwrap();
    assert!(!replayed);
    let r = repo
        .execute_sql("SELECT count(*) FROM no_such_table")
        .unwrap();
    assert_eq!(r.rows[0][0].as_i64().unwrap(), 1);
}

#[test]
fn key_rules_and_reads() {
    let (_d, repo) = repo();
    assert!(repo
        .execute_sql_idempotent("INSERT INTO notes VALUES (1,'x')", "  ")
        .is_err());
    let long = "x".repeat(201);
    assert!(repo
        .execute_sql_idempotent("INSERT INTO notes VALUES (1,'x')", &long)
        .is_err());
    // Reads ignore the key and leave no receipt.
    let (r, replayed) = repo.execute_sql_idempotent("SELECT 1", "read-key").unwrap();
    assert!(!replayed);
    assert_eq!(r.row_count, 1);
    let receipts = repo
        .execute_sql("SELECT count(*) FROM sys_write_receipts")
        .unwrap();
    assert_eq!(receipts.rows[0][0].as_i64().unwrap(), 0);
}

#[test]
fn concurrent_retries_still_write_once() {
    let (_d, repo) = repo();
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let repo = repo.clone();
            std::thread::spawn(move || {
                repo.execute_sql_idempotent("INSERT INTO notes VALUES (7, 'race')", "same")
                    .unwrap()
                    .1
            })
        })
        .collect();
    let replays: usize = handles
        .into_iter()
        .map(|h| h.join().unwrap() as usize)
        .sum();
    assert_eq!(replays, 3);
    assert_eq!(count(&repo), 1);
}
