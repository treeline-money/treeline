//! `status` freshness fields: per-integration last successful sync time and
//! stale manual balances. Syncs run against an in-process fake Lunch Flow API.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;
use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::domain::{Account, BalanceSnapshot};
use treeline_core::services::{AccountMode, StatusService, SyncService};

/// Minimal Lunch Flow API: `n_accounts` active accounts, a balance each, and
/// `tx_per_account` transactions each. Returns the base URL and a log of
/// request paths (with query strings).
fn fake_lunchflow(n_accounts: usize, tx_per_account: usize) -> (String, Arc<Mutex<Vec<String>>>) {
    fake_lunchflow_with(n_accounts, tx_per_account, false)
}

/// Like `fake_lunchflow`, but transaction requests fail with a 500 when
/// `fail_transactions` is set (Lunch Flow reports these as warnings).
fn fake_lunchflow_with(
    n_accounts: usize,
    tx_per_account: usize,
    fail_transactions: bool,
) -> (String, Arc<Mutex<Vec<String>>>) {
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
                    ["accounts", _, "balance"] => {
                        serde_json::json!({ "balance": { "amount": 1234.56, "currency": "USD" } })
                    }
                    ["accounts", _, "transactions"] if fail_transactions => {
                        let _ = stream.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        return;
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

fn setup() -> (TempDir, Arc<DuckDbRepository>, SyncService, StatusService) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    let repo = Arc::new(DuckDbRepository::new(&dir.join("treeline.duckdb"), None).unwrap());
    repo.ensure_schema().unwrap();
    let sync = SyncService::new(repo.clone(), dir);
    let status = StatusService::new(repo.clone());
    (temp, repo, sync, status)
}

fn last_synced(status: &StatusService, name: &str) -> Option<String> {
    status
        .get_status()
        .unwrap()
        .integrations
        .into_iter()
        .find(|i| i.name == name)
        .expect("integration listed in status")
        .last_synced_at
}

#[test]
fn last_synced_at_tracks_only_real_successful_syncs() {
    let (base, _log) = fake_lunchflow(2, 3);
    let (_temp, repo, sync, status) = setup();
    sync.setup_lunchflow("test-key", Some(&base)).unwrap();

    // Configured but never synced.
    assert_eq!(last_synced(&status, "lunchflow"), None);

    // A dry run is not a sync.
    sync.sync(Some("lunchflow"), true, false, None).unwrap();
    assert_eq!(last_synced(&status, "lunchflow"), None);

    // A real sync records the time, in UTC RFC 3339.
    let before = Utc::now() - chrono::Duration::seconds(2);
    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    let recorded = last_synced(&status, "lunchflow").expect("recorded after a sync");
    let parsed = chrono::DateTime::parse_from_rfc3339(&recorded).expect("RFC 3339");
    assert!(parsed >= before && parsed <= Utc::now() + chrono::Duration::seconds(2));

    // Re-saving the integration's settings keeps the time, and a sync that
    // fails (API unreachable) leaves it unchanged.
    repo.upsert_integration(
        "lunchflow",
        &serde_json::json!({"apiKey": "test-key", "baseUrl": "http://127.0.0.1:9/api/v1"}),
    )
    .unwrap();
    assert_eq!(
        last_synced(&status, "lunchflow").as_deref(),
        Some(recorded.as_str())
    );
    let failed = sync.sync(Some("lunchflow"), false, false, None);
    let errored = match &failed {
        Err(_) => true,
        Ok(r) => r.results.iter().any(|r| r.error.is_some()),
    };
    assert!(errored, "sync against an unreachable API should fail");
    assert_eq!(
        last_synced(&status, "lunchflow").as_deref(),
        Some(recorded.as_str())
    );
}

#[test]
fn stale_manual_balances_lists_only_old_manual_accounts() {
    let (_temp, repo, _sync, status) = setup();
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let snapshot = |id: &str, date: NaiveDate| {
        repo.add_balance_snapshot(&BalanceSnapshot::new(
            id,
            Decimal::new(100, 0),
            date.and_hms_opt(12, 0, 0).unwrap(),
            "manual",
        ))
        .unwrap();
    };
    let account = |name: &str, manual: bool| {
        let mut a = Account::new(name);
        a.is_manual = manual;
        repo.upsert_account(&a).unwrap();
        a.id
    };

    let house = account("House value", true);
    snapshot(&house, NaiveDate::from_ymd_opt(2026, 6, 1).unwrap());
    snapshot(&house, NaiveDate::from_ymd_opt(2026, 5, 1).unwrap());
    let fresh = account("529", true);
    snapshot(&fresh, NaiveDate::from_ymd_opt(2026, 12, 14).unwrap());
    let edge = account("Exactly 30 days", true);
    snapshot(&edge, NaiveDate::from_ymd_opt(2026, 11, 20).unwrap());
    let older = account("Old mortgage", true);
    snapshot(&older, NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
    let linked = account("Linked but old", false);
    snapshot(&linked, NaiveDate::from_ymd_opt(2026, 1, 1).unwrap());
    account("Manual, no balance yet", true);

    let s = status.get_status_as_of(today).unwrap();
    let stale: Vec<(&str, Option<&str>, Option<i64>)> = s
        .stale_manual_balances
        .iter()
        .map(|b| (b.name.as_str(), b.balance_as_of.as_deref(), b.days_old))
        .collect();
    assert_eq!(
        stale,
        vec![
            ("Manual, no balance yet", None, None),
            ("Old mortgage", Some("2026-01-01"), Some(353)),
            ("House value", Some("2026-06-01"), Some(202)),
        ]
    );

    // Every account reports its latest balance date and manual flag.
    let by_name = |n: &str| s.accounts.iter().find(|a| a.name == n).unwrap();
    assert_eq!(
        by_name("House value").balance_as_of.as_deref(),
        Some("2026-06-01")
    );
    assert!(by_name("House value").is_manual);
    assert_eq!(
        by_name("Linked but old").balance_as_of.as_deref(),
        Some("2026-01-01")
    );
    assert!(!by_name("Linked but old").is_manual);
    assert_eq!(by_name("Manual, no balance yet").balance_as_of, None);
    assert_eq!(by_name("House value").transactions_until, None);
}

#[test]
fn each_account_says_up_to_when_it_has_all_transactions() {
    let until = |status: &StatusService| -> Vec<Option<String>> {
        let accounts = status.get_status().unwrap().accounts;
        accounts.into_iter().map(|a| a.transactions_until).collect()
    };
    // Balances don't count, and neither do transactions that couldn't be fetched.
    let (base, _log) = fake_lunchflow_with(2, 3, true);
    let (_temp, _repo, sync, status) = setup();
    sync.setup_lunchflow("test-key", Some(&base)).unwrap();
    sync.sync(Some("lunchflow"), false, true, None).unwrap();
    assert_eq!(until(&status), [None, None]);
    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    assert_eq!(until(&status), [None, None]);

    let (base, _log) = fake_lunchflow(2, 3);
    let (_temp, repo, sync, status) = setup();
    sync.setup_lunchflow("test-key", Some(&base)).unwrap();
    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    let today = Utc::now().date_naive().to_string();
    for until in until(&status) {
        let until = until.unwrap();
        assert!(until.starts_with(&today) && until.ends_with('Z'), "{until}");
    }
    // One whose bank has a problem stays behind.
    repo.execute_sql(
        "UPDATE sys_account_syncs SET last_synced_at = '2026-01-02 03:04:05'
         WHERE account_id = (SELECT min(account_id) FROM sys_account_syncs)",
    )
    .unwrap();
    let behind = Some("2026-01-02T03:04:05Z".to_string());
    assert_eq!(until(&status).iter().filter(|u| **u == behind).count(), 1);
    // Without transactions there's nothing to be behind with.
    for mode in [AccountMode::BalancesOnly, AccountMode::Disabled] {
        sync.set_account_mode("lunchflow", "1000", mode).unwrap();
        assert_eq!(until(&status).iter().flatten().count(), 1);
    }
    sync.set_account_mode("lunchflow", "1000", AccountMode::Full)
        .unwrap();
    assert_eq!(until(&status).iter().flatten().count(), 2);
}

#[test]
fn partial_or_balances_only_syncs_do_not_count_as_fresh() {
    // Transactions fail for every account: the sync completes, but with
    // provider warnings, so it must not look like a clean sync.
    let (base, _log) = fake_lunchflow_with(2, 3, true);
    let (_temp, _repo, sync, status) = setup();
    sync.setup_lunchflow("test-key", Some(&base)).unwrap();
    let result = sync.sync(Some("lunchflow"), false, false, None).unwrap();
    assert!(
        !result.results[0].provider_warnings.is_empty(),
        "failed transaction fetches should surface as warnings"
    );
    assert_eq!(last_synced(&status, "lunchflow"), None);

    // A balances-only sync never fetches transactions.
    let (base, _log) = fake_lunchflow(2, 3);
    let (_temp, _repo, sync, status) = setup();
    sync.setup_lunchflow("test-key", Some(&base)).unwrap();
    sync.sync(Some("lunchflow"), false, true, None).unwrap();
    assert_eq!(last_synced(&status, "lunchflow"), None);

    // The same integration's next full sync counts.
    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    assert!(last_synced(&status, "lunchflow").is_some());
}

#[test]
fn lunchflow_requests_use_date_filters() {
    let (base, log) = fake_lunchflow(2, 3);
    let (_temp, _repo, sync, _status) = setup();
    sync.setup_lunchflow("test-key", Some(&base)).unwrap();
    let today = Utc::now().date_naive();
    let tx_requests = |log: &Arc<Mutex<Vec<String>>>| -> Vec<String> {
        let mut entries = log.lock().unwrap();
        let out = entries
            .iter()
            .filter(|p| p.contains("/transactions"))
            .cloned()
            .collect();
        entries.clear();
        out
    };
    tx_requests(&log);

    // First sync: accounts have no transactions yet, so full history.
    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    let first = tx_requests(&log);
    assert_eq!(first.len(), 2, "{first:?}");
    for p in &first {
        assert!(!p.contains("pending"), "{p}");
        assert!(p.contains("from=2000-01-01"), "{p}");
        assert!(p.contains(&format!("to={today}")), "{p}");
    }

    // Next sync: incremental window (latest transaction minus 7 days).
    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    let second = tx_requests(&log);
    let from = today - chrono::Duration::days(7);
    assert_eq!(second.len(), 2, "{second:?}");
    assert!(
        second.iter().all(|p| p.contains(&format!("from={from}"))),
        "{second:?}"
    );

    // An explicit lookback applies to every account.
    sync.sync(Some("lunchflow"), false, false, Some(30))
        .unwrap();
    let third = tx_requests(&log);
    let from = today - chrono::Duration::days(30);
    assert!(
        third.iter().all(|p| p.contains(&format!("from={from}"))),
        "{third:?}"
    );
}
