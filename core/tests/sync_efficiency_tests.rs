//! Sync must not open a database connection per account.
//!
//! Every connection is a fresh DuckDB instance (and, for encrypted databases,
//! an attach + decrypt), so on a small hub VM the old one-connection-per-row
//! sync took minutes. These tests drive a real sync against an in-process fake
//! Lunch Flow API and pin both the result and the connection count.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use tempfile::TempDir;
use treeline_core::adapters::duckdb::{connections_opened, DuckDbRepository};
use treeline_core::services::SyncService;

/// Minimal Lunch Flow API: `n_accounts` active accounts, a balance each, and
/// `tx_per_account` transactions each. Returns the base URL and a log of
/// request paths (with query strings).
fn fake_lunchflow(n_accounts: usize, tx_per_account: usize) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let log_thread = log.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let log = log_thread.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    return;
                }
                // Drain headers.
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut _body = vec![0u8; content_length];
                let _ = reader.read_exact(&mut _body);

                let target = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                log.lock().unwrap().push(target.clone());
                let path = target.split('?').next().unwrap_or("");
                let path = path.strip_prefix("/api/v1").unwrap_or(path);
                let parts: Vec<&str> = path.trim_matches('/').split('/').collect();

                let body = match parts.as_slice() {
                    ["accounts"] => {
                        let accounts: Vec<_> = (0..n_accounts)
                            .map(|i| {
                                serde_json::json!({
                                    "id": 1000 + i,
                                    "name": format!("Account {i}"),
                                    "institution_name": "Test Bank",
                                    "currency": "USD",
                                    "status": "ACTIVE"
                                })
                            })
                            .collect();
                        serde_json::json!({ "accounts": accounts, "total": n_accounts })
                    }
                    ["accounts", _id, "balance"] => {
                        serde_json::json!({ "balance": { "amount": balance_for(parts[1]), "currency": "USD" } })
                    }
                    ["accounts", id, "transactions"] => {
                        let today = chrono::Utc::now().date_naive();
                        let txs: Vec<_> = (0..tx_per_account)
                            .map(|i| {
                                serde_json::json!({
                                    "id": format!("tx-{id}-{i}"),
                                    "accountId": id,
                                    "amount": -10.5 - i as f64,
                                    "currency": "USD",
                                    "date": (today - chrono::Duration::days(i as i64 % 5)).to_string(),
                                    "merchant": format!("Shop {i}"),
                                    "description": format!("PURCHASE {i}"),
                                    "isPending": false
                                })
                            })
                            .collect();
                        serde_json::json!({ "transactions": txs, "total": tx_per_account })
                    }
                    _ => {
                        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        return;
                    }
                };
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            });
        }
    });
    (base, log)
}

/// Each fake account's balance equals its id, so a balance attached to the
/// wrong account (e.g. by out-of-order parallel fetches) is detectable.
fn balance_for(id: &str) -> f64 {
    id.parse().unwrap_or(0.0)
}

fn count(repo: &DuckDbRepository, sql: &str) -> i64 {
    let r = repo.execute_query(sql).unwrap();
    r.rows[0][0].as_i64().unwrap()
}

/// Set up a fresh database with a Lunch Flow integration pointed at a fake
/// API, run an initial sync, then return how many connections a second
/// (daily, incremental) sync opened.
fn daily_sync_connections(n_accounts: usize) -> (TempDir, Arc<DuckDbRepository>, u64) {
    let (base, _log) = fake_lunchflow(n_accounts, 4);
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let repo = Arc::new(DuckDbRepository::new(&dir.join("treeline.duckdb"), None).unwrap());
    repo.ensure_schema().unwrap();
    let sync = SyncService::new(repo.clone(), dir);
    sync.setup_lunchflow("test-key", Some(&base)).unwrap();

    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    let before = connections_opened();
    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    let opened = connections_opened() - before;
    (temp, repo, opened)
}

// One test function on purpose: the connection counter is process-wide, so
// parallel tests in this binary would muddle each other's counts.
#[test]
fn sync_writes_are_batched_and_correct() {
    let (_t_small, _repo_small, small) = daily_sync_connections(3);
    let (_t_big, repo, big) = daily_sync_connections(13);

    eprintln!("daily sync opened {small} connections (3 accounts), {big} (13 accounts)");

    // Data: two syncs of 13 accounts -> 13 accounts, 26 snapshots,
    // 52 transactions (second sync deduplicated), no duplicate provider ids.
    assert_eq!(count(&repo, "SELECT COUNT(*) FROM sys_accounts"), 13);
    assert_eq!(
        count(&repo, "SELECT COUNT(*) FROM sys_balance_snapshots"),
        26
    );
    assert_eq!(count(&repo, "SELECT COUNT(*) FROM sys_transactions"), 52);
    assert!(repo.check_duplicate_lf_ids().unwrap().is_empty());
    // Balances are fetched in parallel; each must land on its own account.
    assert_eq!(
        count(
            &repo,
            "SELECT COUNT(*) FROM sys_balance_snapshots s JOIN sys_accounts a USING (account_id)
             WHERE s.balance <> CAST(a.lf_id AS DOUBLE)"
        ),
        0,
        "a balance was attached to the wrong account"
    );

    // Connections: independent of the number of accounts (it used to grow by
    // two per account), and a small constant overall.
    assert_eq!(
        small, big,
        "daily sync opened {small} connections for 3 accounts but {big} for 13"
    );
    assert!(big <= 15, "daily sync opened {big} connections");
}
