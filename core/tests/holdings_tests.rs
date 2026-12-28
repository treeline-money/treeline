//! Investment holdings: opt-in per account, sync, storage, retention.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use chrono::{Duration, NaiveDate, Utc};
use rust_decimal::Decimal;
use std::str::FromStr;
use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::domain::{Holding, HoldingsSnapshot};
use treeline_core::services::{HoldingsService, StatusService, SyncService};

/// Fake Lunch Flow. Accounts 2001 (brokerage, 2 funds + cash), 2002 (401k fund
/// known only by name), 2003 (empty IRA), 2004 (provider without holdings:
/// 501). `holdings_status` overrides the HTTP status of holdings calls.
struct Fake {
    base: String,
    log: Arc<Mutex<Vec<String>>>,
    holdings_status: Arc<Mutex<u16>>,
}

fn holdings_body(id: &str) -> Option<serde_json::Value> {
    let sec = |name: &str, ticker: Option<&str>, cusip: Option<&str>| serde_json::json!({"tickerSymbol": ticker, "figi": null, "cusp": cusip, "isin": null, "name": name, "currency": "USD"});
    let pos = |s: serde_json::Value, q: f64, p: f64, v: f64, cb: Option<f64>| serde_json::json!({"security": s, "quantity": q, "price": p, "value": v, "costBasis": cb, "currency": "USD", "raw": {"quiltt": {"id": "hld_x"}}});
    match id {
        "2001" => Some(serde_json::json!({
            "holdings": [
                pos(sec("TOTAL MARKET INDEX", Some("TMKT"), Some("111111111")), 100.0, 25.0, 2500.0, Some(2000.0)),
                pos(sec("INTL INDEX", Some("INTL"), Some("222222222")), 50.0, 15.0, 750.0, Some(800.0)),
                pos(sec("GOVERNMENT MONEY MARKET", Some("CASHX"), Some("333333333")), 0.29, 1.0, 0.29, None),
            ],
            "totalValue": 3250.2900000000004, "currency": "USD"})),
        "2002" => Some(serde_json::json!({
            "holdings": [pos(sec("TARGET 2055 TRUST", None, None), 2894.344, 155.4, 449781.06, None)],
            "totalValue": 449781.06, "currency": "USD"})),
        "2003" => Some(serde_json::json!({"holdings": [], "totalValue": 0, "currency": "USD"})),
        _ => None,
    }
}

fn fake_lunchflow() -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let holdings_status = Arc::new(Mutex::new(200u16));
    let (log_t, status_t) = (log.clone(), holdings_status.clone());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (log, hs) = (log_t.clone(), status_t.clone());
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    return;
                }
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
                let mut body = vec![0u8; content_length];
                let _ = reader.read_exact(&mut body);
                let target = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                log.lock().unwrap().push(target.clone());
                let path = target.split('?').next().unwrap_or("");
                let path = path.strip_prefix("/api/v1").unwrap_or(path);
                let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
                let reply = |stream: &mut std::net::TcpStream, code: u16, body: String| {
                    let _ = write!(stream, "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                };
                match parts.as_slice() {
                    ["accounts"] => {
                        let accounts: Vec<_> = ["2001", "2002", "2003", "2004"]
                            .iter()
                            .map(|id| serde_json::json!({"id": id.parse::<i64>().unwrap(), "name": format!("Account {id}"), "institution_name": "Fidelity", "currency": "USD", "status": "ACTIVE"}))
                            .collect();
                        reply(
                            &mut stream,
                            200,
                            serde_json::json!({"accounts": accounts, "total": 4}).to_string(),
                        )
                    }
                    ["accounts", _, "balance"] => reply(
                        &mut stream,
                        200,
                        r#"{"balance":{"amount":100.0,"currency":"USD"}}"#.into(),
                    ),
                    ["accounts", _, "transactions"] => {
                        reply(&mut stream, 200, r#"{"transactions":[],"total":0}"#.into())
                    }
                    ["accounts", id, "holdings"] => {
                        let code = *hs.lock().unwrap();
                        if code != 200 {
                            return reply(
                                &mut stream,
                                code,
                                r#"{"error":"x","message":"x"}"#.into(),
                            );
                        }
                        match holdings_body(id) {
                            Some(b) => reply(&mut stream, 200, b.to_string()),
                            None => reply(
                                &mut stream,
                                501,
                                r#"{"error":"not_supported","message":"Holdings not supported"}"#
                                    .into(),
                            ),
                        }
                    }
                    _ => reply(&mut stream, 404, String::new()),
                }
            });
        }
    });
    Fake {
        base,
        log,
        holdings_status,
    }
}

fn setup() -> (
    TempDir,
    Arc<DuckDbRepository>,
    SyncService,
    HoldingsService,
    Fake,
) {
    let temp = TempDir::new().unwrap();
    let repo = Arc::new(DuckDbRepository::new(&temp.path().join("treeline.duckdb"), None).unwrap());
    repo.ensure_schema().unwrap();
    let sync = SyncService::new(repo.clone(), temp.path().to_path_buf());
    let fake = fake_lunchflow();
    sync.setup_lunchflow("test-key", Some(&fake.base)).unwrap();
    let holdings = HoldingsService::new(repo.clone());
    (temp, repo, sync, holdings, fake)
}

fn q(repo: &DuckDbRepository, sql: &str) -> Vec<Vec<serde_json::Value>> {
    repo.execute_sql(sql).unwrap().rows
}

fn holdings_calls(fake: &Fake) -> usize {
    fake.log
        .lock()
        .unwrap()
        .iter()
        .filter(|p| p.contains("/holdings"))
        .count()
}

fn sync_lf(sync: &SyncService) -> treeline_core::services::HoldingsSyncSummary {
    let mut r = sync.sync(Some("lunchflow"), false, false, None).unwrap();
    let r = r.results.remove(0);
    assert!(r.error.is_none(), "{:?}", r.error);
    r.holdings.expect("holdings summary")
}

#[test]
fn holdings_are_off_by_default() {
    let (_t, repo, sync, holdings, fake) = setup();
    let r = sync.sync(Some("lunchflow"), false, false, None).unwrap();
    assert!(r.results[0].holdings.is_none());
    assert_eq!(holdings_calls(&fake), 0);
    assert_eq!(
        q(&repo, "SELECT count(*) FROM sys_holding_snapshots"),
        vec![vec![serde_json::json!(0)]]
    );
    let list = holdings.list().unwrap();
    assert_eq!(list.len(), 4);
    assert!(list.iter().all(|a| !a.holdings_enabled));
}

#[test]
fn enabled_accounts_get_snapshots_and_positions() {
    let (_t, repo, sync, holdings, fake) = setup();
    sync.sync(Some("lunchflow"), false, false, None).unwrap(); // discover accounts
    holdings
        .set(
            &[
                "Account 2001".into(),
                "account 2002".into(),
                "Account 2003".into(),
                "Account 2004".into(),
            ],
            true,
        )
        .unwrap();

    let s = sync_lf(&sync);
    assert_eq!((s.accounts, s.saved, s.positions), (4, 3, 4), "{s:?}");
    assert!(
        s.warnings.is_empty(),
        "501 is not a warning: {:?}",
        s.warnings
    );
    assert_eq!(holdings_calls(&fake), 4);

    let today = Utc::now().date_naive().to_string();
    let snaps = q(&repo, "SELECT a.name, s.as_of::VARCHAR, s.total_value::VARCHAR, s.position_count FROM sys_holding_snapshots s JOIN sys_accounts a USING (account_id) ORDER BY 1");
    let expected: Vec<Vec<serde_json::Value>> = vec![
        vec![
            "Account 2001".into(),
            today.clone().into(),
            "3250.29".into(),
            3.into(),
        ],
        vec![
            "Account 2002".into(),
            today.clone().into(),
            "449781.06".into(),
            1.into(),
        ],
        vec![
            "Account 2003".into(),
            today.clone().into(),
            "0.00".into(),
            0.into(),
        ],
    ];
    assert_eq!(snaps, expected);

    let rows = q(&repo, "SELECT account_name, security_key, ticker, quantity::VARCHAR, value::VARCHAR, cost_basis::VARCHAR, gain::VARCHAR, round(weight, 4)::VARCHAR FROM holdings ORDER BY value DESC");
    let expected: Vec<serde_json::Value> = vec![
        serde_json::json!("Account 2002"),
        "name:target 2055 trust".into(),
        serde_json::Value::Null,
        "2894.34400000".into(),
        "449781.06".into(),
        serde_json::Value::Null,
        serde_json::Value::Null,
        "1.0".into(),
    ];
    assert_eq!(rows[0], expected);
    assert_eq!(rows[1][1], serde_json::json!("cusip:111111111"));
    assert_eq!(rows[1][6], serde_json::json!("500.00"));
    assert_eq!(rows[2][6], serde_json::json!("-50.00"));
    assert_eq!(rows[3][2], serde_json::json!("CASHX"));
    assert_eq!(rows[3][6], serde_json::Value::Null, "no basis, no gain");

    // Same-day re-sync replaces the day's snapshot; nothing doubles.
    sync_lf(&sync);
    assert_eq!(
        q(&repo, "SELECT count(*) FROM holdings_history"),
        vec![vec![serde_json::json!(4)]]
    );
    assert_eq!(
        q(&repo, "SELECT count(*) FROM sys_holding_snapshots"),
        vec![vec![serde_json::json!(3)]]
    );
}

#[test]
fn skipped_accounts_get_no_holdings_and_disable_keeps_history() {
    let (_t, repo, sync, holdings, fake) = setup();
    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    holdings
        .set(&["Account 2001".into(), "Account 2002".into()], true)
        .unwrap();
    // Skip 2002 the way the desktop app does (disabled: true).
    let mut settings = repo
        .get_integrations()
        .unwrap()
        .into_iter()
        .find(|i| i.name == "lunchflow")
        .unwrap()
        .settings;
    let lf_id_2002 = "2002";
    settings["accountSettings"][lf_id_2002]["disabled"] = serde_json::json!(true);
    repo.upsert_integration("lunchflow", &settings).unwrap();

    let s = sync_lf(&sync);
    assert_eq!((s.accounts, s.saved), (1, 1));
    assert_eq!(holdings_calls(&fake), 1);
    let list = holdings.list().unwrap();
    let a2002 = list.iter().find(|a| a.name == "Account 2002").unwrap();
    assert!(a2002.holdings_enabled && a2002.skipped);

    holdings.set(&["Account 2001".into()], false).unwrap();
    let r = sync.sync(Some("lunchflow"), false, false, None).unwrap();
    assert!(r.results[0].holdings.is_none());
    assert_eq!(
        q(&repo, "SELECT count(*) FROM holdings_history"),
        vec![vec![serde_json::json!(3)]],
        "history kept"
    );
    // Settings written by the desktop toggle survive.
    let settings = repo
        .get_integrations()
        .unwrap()
        .into_iter()
        .find(|i| i.name == "lunchflow")
        .unwrap()
        .settings;
    assert_eq!(
        settings["accountSettings"]["2002"]["disabled"],
        serde_json::json!(true)
    );
}

#[test]
fn holdings_failures_are_warnings_that_do_not_block_freshness() {
    let (_t, repo, sync, holdings, fake) = setup();
    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    holdings.set(&["Account 2001".into()], true).unwrap();
    *fake.holdings_status.lock().unwrap() = 500;
    let mut r = sync.sync(Some("lunchflow"), false, false, None).unwrap();
    let r = r.results.remove(0);
    assert!(r.provider_warnings.is_empty());
    let s = r.holdings.unwrap();
    assert_eq!((s.accounts, s.saved), (1, 0));
    assert_eq!(s.warnings.len(), 1);
    assert_eq!(
        q(&repo, "SELECT count(*) FROM sys_holding_snapshots"),
        vec![vec![serde_json::json!(0)]]
    );
    let status = StatusService::new(repo.clone()).get_status().unwrap();
    assert!(status
        .integrations
        .iter()
        .any(|i| i.name == "lunchflow" && i.last_synced_at.is_some()));
}

#[test]
fn set_refuses_unknown_ambiguous_and_non_lunchflow_accounts() {
    let (_t, repo, sync, holdings, _fake) = setup();
    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    repo.execute_sql("INSERT INTO sys_accounts (account_id, name, currency, is_manual, created_at, updated_at) VALUES ('00000000-0000-4000-8000-000000000001', 'House', 'USD', true, now(), now())").unwrap();
    assert!(holdings
        .set(&["Nope".into()], true)
        .unwrap_err()
        .to_string()
        .contains("No account"));
    assert!(holdings
        .set(&["House".into()], true)
        .unwrap_err()
        .to_string()
        .contains("Lunch Flow"));
    repo.execute_sql("UPDATE sys_accounts SET nickname = 'Account 2001' WHERE lf_id = '2002'")
        .unwrap();
    assert!(holdings
        .set(&["Account 2001".into()], true)
        .unwrap_err()
        .to_string()
        .contains("matches 2"));
    // Nothing was written by the failed calls.
    assert!(holdings.list().unwrap().iter().all(|a| !a.holdings_enabled));
}

// ---- Storage and retention, through the repository directly ----

fn d(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

fn snap(holdings: Vec<Holding>) -> HoldingsSnapshot {
    HoldingsSnapshot {
        provider_account_id: "x".into(),
        total_value: Some(Decimal::from(1)),
        currency: Some("USD".into()),
        holdings,
    }
}

fn pos(name: &str, cusip: Option<&str>, q: &str) -> Holding {
    Holding {
        name: Some(name.into()),
        cusip: cusip.map(Into::into),
        quantity: Some(Decimal::from_str(q).unwrap()),
        value: Some(Decimal::from_str(q).unwrap()),
        cost_basis: Some(Decimal::from(1)),
        ..Default::default()
    }
}

fn repo_only() -> (TempDir, Arc<DuckDbRepository>) {
    let temp = TempDir::new().unwrap();
    let repo = Arc::new(DuckDbRepository::new(&temp.path().join("treeline.duckdb"), None).unwrap());
    repo.ensure_schema().unwrap();
    (temp, repo)
}

fn kept_dates(repo: &DuckDbRepository, account: &str) -> Vec<String> {
    q(repo, &format!("SELECT as_of::VARCHAR FROM sys_holding_snapshots WHERE account_id = '{account}' ORDER BY 1"))
        .into_iter()
        .map(|r| r[0].as_str().unwrap().to_string())
        .collect()
}

/// Save a snapshot "as of" `day`, with retention computed as if today were `day`.
fn save(repo: &DuckDbRepository, account: &str, day: &str, s: &HoldingsSnapshot) {
    let day = d(day);
    repo.save_holdings_snapshot(account, day, s, "lunchflow", day - Duration::days(90))
        .unwrap();
}

#[test]
fn a_removed_account_takes_its_holdings_with_it() {
    let (_dir, repo) = repo_only();
    let one = snap(vec![pos("Fund", Some("111111111"), "1")]);
    for account in ["a1", "a2"] {
        save(&repo, account, "2026-05-04", &one);
    }
    repo.delete_account("a1").unwrap();
    let left = q(&repo, "SELECT account_id FROM holdings");
    assert_eq!(left, [["a2"]]);
}

#[test]
fn retention_keeps_90_days_then_last_snapshot_per_month() {
    let (_t, repo) = repo_only();
    let a = "brokerage";
    let s = snap(vec![pos("FUND", Some("111111111"), "1")]);
    // Daily-ish syncs in Aug and Sep, mid-month last sync in Oct.
    for day in [
        "2026-08-01",
        "2026-08-15",
        "2026-08-31",
        "2026-09-01",
        "2026-09-21",
        "2026-09-30",
        "2026-10-05",
        "2026-10-12",
    ] {
        save(&repo, a, day, &s);
    }
    // A 4-month gap, then a sync on Mar 1 2027 (cutoff Dec 1 2026).
    save(&repo, a, "2027-03-01", &s);
    assert_eq!(
        kept_dates(&repo, a),
        vec!["2026-08-31", "2026-09-30", "2026-10-12", "2027-03-01"],
        "one per month (its real date), months without syncs stay empty"
    );
    // Positions follow their snapshots.
    assert_eq!(
        q(&repo, "SELECT count(*) FROM holdings_history"),
        vec![vec![serde_json::json!(4)]]
    );
}

#[test]
fn retention_straddling_month_and_per_account() {
    let (_t, repo) = repo_only();
    let (a, b) = ("brokerage", "retirement");
    let s = snap(vec![pos("FUND", Some("111111111"), "1")]);
    for day in ["2026-09-01", "2026-09-21", "2026-09-22", "2026-09-30"] {
        save(&repo, a, day, &s);
    }
    save(&repo, b, "2026-09-01", &s);
    // Today Dec 21: cutoff Sep 22. Sep 1 and 21 are older and not September's
    // latest (Sep 30 is), so they go; Sep 22 and 30 are inside the window.
    save(&repo, a, "2026-12-21", &s);
    assert_eq!(
        kept_dates(&repo, a),
        vec!["2026-09-22", "2026-09-30", "2026-12-21"]
    );
    // Account b is untouched by a's retention.
    assert_eq!(kept_dates(&repo, b), vec!["2026-09-01"]);
}

#[test]
fn security_keys_stay_stable_and_lots_merge() {
    let (_t, repo) = repo_only();
    let a = "brokerage";
    // Day 1: fund known only by name.
    save(
        &repo,
        a,
        "2026-12-01",
        &snap(vec![pos("Target  2055 Trust", None, "10")]),
    );
    // Day 2: provider now sends a CUSIP for it, plus two lots of another fund.
    save(
        &repo,
        a,
        "2026-12-02",
        &snap(vec![
            pos("TARGET 2055 TRUST", Some("999999999"), "11"),
            pos("APPLE INC", Some("037833100"), "1.5"),
            pos("APPLE INC", Some("037833100"), "2.25"),
        ]),
    );
    let rows = q(&repo, "SELECT as_of::VARCHAR, security_key, cusip, quantity::VARCHAR, cost_basis::VARCHAR FROM holdings_history ORDER BY 1, 2");
    let expected: Vec<Vec<serde_json::Value>> = vec![
        vec![
            "2026-12-01".into(),
            "name:target 2055 trust".into(),
            serde_json::Value::Null,
            "10.00000000".into(),
            "1.00".into(),
        ],
        vec![
            "2026-12-02".into(),
            "cusip:037833100".into(),
            "037833100".into(),
            "3.75000000".into(),
            "2.00".into(),
        ],
        vec![
            "2026-12-02".into(),
            "name:target 2055 trust".into(),
            "999999999".into(),
            "11.00000000".into(),
            "1.00".into(),
        ],
    ];
    assert_eq!(rows, expected);
    assert_eq!(
        q(
            &repo,
            "SELECT position_count FROM sys_holding_snapshots WHERE as_of = DATE '2026-12-02'"
        ),
        vec![vec![serde_json::json!(2)]]
    );
}

#[test]
fn hub_merges_treat_a_snapshot_as_one_unit() {
    use diffy_duck::{DatabaseConfig, DiffOptions, Merge3Strategy};
    let t = TempDir::new().unwrap();
    let a = "brokerage";
    // Desktop and hub both start from the same base file, as in real use.
    let base = t.path().join("base.duckdb");
    {
        let repo = DuckDbRepository::new(&base, None).unwrap();
        repo.ensure_schema().unwrap();
        save(
            &repo,
            a,
            "2026-12-01",
            &snap(vec![pos("FUND", Some("111111111"), "1")]),
        );
    }
    let make = |name: &str| {
        let path = t.path().join(name);
        std::fs::copy(&base, &path).unwrap();
        let repo = DuckDbRepository::new(&path, None).unwrap();
        (path, repo)
    };
    // Desktop re-syncs Dec 1 and adds Dec 2; hub adds Dec 3.
    let (local, local_repo) = make("local.duckdb");
    save(
        &local_repo,
        a,
        "2026-12-01",
        &snap(vec![pos("FUND", Some("111111111"), "2")]),
    );
    save(
        &local_repo,
        a,
        "2026-12-02",
        &snap(vec![pos("FUND", Some("111111111"), "3")]),
    );
    let (hub, hub_repo) = make("hub.duckdb");
    save(
        &hub_repo,
        a,
        "2026-12-03",
        &snap(vec![
            pos("FUND", Some("111111111"), "4"),
            pos("OTHER", Some("222222222"), "1"),
        ]),
    );
    drop((local_repo, hub_repo));

    let cfg = |p: &std::path::Path| DatabaseConfig::new(p.to_string_lossy());
    let report = diffy_duck::diff3(
        &cfg(&base),
        &cfg(&local),
        &cfg(&hub),
        &DiffOptions::default(),
    )
    .unwrap();
    assert_eq!(report.summary.total_conflicts, 0);
    let merged = t.path().join("merged.duckdb");
    std::fs::copy(&base, &merged).unwrap();
    diffy_duck::merge3(
        &cfg(&merged),
        &cfg(&local),
        &cfg(&hub),
        &Merge3Strategy::FailOnConflict,
    )
    .unwrap();
    let repo = DuckDbRepository::new(&merged, None).unwrap();
    let rows = q(&repo, "SELECT as_of::VARCHAR, security_key, quantity::VARCHAR FROM holdings_history ORDER BY 1, 2");
    let expected: Vec<Vec<serde_json::Value>> = vec![
        vec![
            "2026-12-01".into(),
            "cusip:111111111".into(),
            "2.00000000".into(),
        ],
        vec![
            "2026-12-02".into(),
            "cusip:111111111".into(),
            "3.00000000".into(),
        ],
        vec![
            "2026-12-03".into(),
            "cusip:111111111".into(),
            "4.00000000".into(),
        ],
        vec![
            "2026-12-03".into(),
            "cusip:222222222".into(),
            "1.00000000".into(),
        ],
    ];
    assert_eq!(rows, expected, "no duplicated positions");
    drop(repo);

    // Both sides re-sync the same day: one conflict, resolved as a whole snapshot.
    let (l2, l2_repo) = make("l2.duckdb");
    save(
        &l2_repo,
        a,
        "2026-12-01",
        &snap(vec![pos("FUND", Some("111111111"), "5")]),
    );
    let (h2, h2_repo) = make("h2.duckdb");
    save(
        &h2_repo,
        a,
        "2026-12-01",
        &snap(vec![
            pos("FUND", Some("111111111"), "6"),
            pos("OTHER", Some("222222222"), "1"),
        ]),
    );
    drop((l2_repo, h2_repo));
    let report =
        diffy_duck::diff3(&cfg(&base), &cfg(&l2), &cfg(&h2), &DiffOptions::default()).unwrap();
    assert_eq!(report.summary.total_conflicts, 1);
    let m2 = t.path().join("m2.duckdb");
    std::fs::copy(&base, &m2).unwrap();
    diffy_duck::merge3(&cfg(&m2), &cfg(&l2), &cfg(&h2), &Merge3Strategy::AcceptB).unwrap();
    let repo = DuckDbRepository::new(&m2, None).unwrap();
    assert_eq!(
        q(&repo, "SELECT count(*) FROM holdings_history"),
        vec![vec![serde_json::json!(2)]]
    );
}

#[test]
fn holdings_survive_encrypting_the_database() {
    use treeline_core::services::{BackupService, EncryptionService};
    let t = TempDir::new().unwrap();
    let db_path = t.path().join("treeline.duckdb");
    let a = "brokerage";
    {
        let repo = DuckDbRepository::new(&db_path, None).unwrap();
        repo.ensure_schema().unwrap();
        save(
            &repo,
            a,
            "2026-12-01",
            &snap(vec![pos("O'BRIEN FUND", Some("111111111"), "1.5")]),
        );
        save(&repo, a, "2026-12-02", &snap(vec![]));
    }
    let enc = EncryptionService::new(t.path().to_path_buf(), db_path.clone());
    let backups = BackupService::new(t.path().to_path_buf(), "treeline.duckdb".to_string());
    enc.encrypt("holdings-test-pwd", &backups).unwrap();
    let key = enc.derive_key_for_connection("holdings-test-pwd").unwrap();
    let repo = DuckDbRepository::new(&db_path, Some(&key)).unwrap();
    assert_eq!(
        q(
            &repo,
            "SELECT as_of::VARCHAR, position_count FROM sys_holding_snapshots ORDER BY 1"
        ),
        vec![
            vec![serde_json::json!("2026-12-01"), serde_json::json!(1)],
            vec![serde_json::json!("2026-12-02"), serde_json::json!(0)]
        ]
    );
    assert_eq!(
        q(
            &repo,
            "SELECT name, quantity::VARCHAR FROM holdings_history"
        ),
        vec![vec![
            serde_json::json!("O'BRIEN FUND"),
            serde_json::json!("1.50000000")
        ]]
    );
    assert_eq!(
        q(&repo, "SELECT count(*) FROM holdings"),
        vec![vec![serde_json::json!(0)]],
        "latest snapshot is empty"
    );
}

// ---------------------------------------------------------------------------
// Asset-class breakdowns (allocation snapshots)
// ---------------------------------------------------------------------------

use treeline_core::domain::AllocationPart;
use treeline_core::services::ClassWeight;

fn cw(class: &str, region: Option<&str>, pct: i64) -> ClassWeight {
    ClassWeight {
        asset_class: class.into(),
        region: region.map(String::from),
        percent: Decimal::from(pct),
    }
}

/// Synced fake: Account 2001 (TMKT, INTL, CASHX) and 2002 (TARGET 2055 TRUST).
fn synced() -> (TempDir, Arc<DuckDbRepository>, HoldingsService) {
    let (t, repo, sync, holdings, _fake) = setup();
    sync.sync(Some("lunchflow"), false, false, None).unwrap();
    holdings
        .set(&["Account 2001".into(), "Account 2002".into()], true)
        .unwrap();
    sync_lf(&sync);
    (t, repo, holdings)
}

fn alloc_rows(repo: &DuckDbRepository) -> Vec<Vec<serde_json::Value>> {
    q(repo, "SELECT security_key, as_of::VARCHAR, to_json(breakdown)::VARCHAR, source FROM sys_allocation_snapshots ORDER BY 1, 2")
}

#[test]
fn classify_validates_before_saving_anything() {
    let (_t, repo, h) = synced();
    let err = |b: Vec<ClassWeight>| {
        h.classify(&["TMKT".into()], None, &b, None, None)
            .unwrap_err()
            .to_string()
    };
    assert!(err(vec![cw("stocks", None, 100)]).contains("Unknown asset class"));
    assert!(err(vec![cw("stock", Some("europe"), 100)]).contains("Unknown region"));
    assert!(err(vec![cw("cash", Some("domestic"), 100)]).contains("cash has no region"));
    assert!(err(vec![
        cw("stock", None, 50),
        cw("stock", Some("domestic"), 50)
    ])
    .contains("both with and without a region"));
    assert!(err(vec![cw("bond", None, 50), cw("bond", None, 50)]).contains("listed twice"));
    assert!(err(vec![
        cw("stock", Some("domestic"), 60),
        cw("bond", None, 30)
    ])
    .contains("add up to 90"));
    assert!(err(vec![cw("stock", None, 0), cw("bond", None, 100)]).contains("more than 0"));
    assert!(err(vec![]).contains("No asset classes"));
    // One unknown security fails the whole call.
    let e = h
        .classify(
            &["TMKT".into(), "NOPE".into()],
            None,
            &[cw("stock", None, 100)],
            None,
            None,
        )
        .unwrap_err();
    assert!(e.to_string().contains("No held security matches \"NOPE\""));
    let future = Utc::now().date_naive() + Duration::days(1);
    assert!(h
        .classify(
            &["TMKT".into()],
            None,
            &[cw("stock", None, 100)],
            None,
            Some(future)
        )
        .is_err());
    assert!(alloc_rows(&repo).is_empty());
}

#[test]
fn breakdowns_are_dated_snapshots_that_keep_history() {
    let (_t, repo, h) = synced();
    let b1 = vec![
        cw("stock", Some("domestic"), 56),
        cw("stock", Some("international"), 37),
        cw("bond", Some("domestic"), 7),
    ];
    // Resolve by exact name, case-insensitive; 2055 has no ticker or CUSIP.
    let saved = h
        .classify(
            &["target 2055 trust".into()],
            None,
            &b1,
            Some("401k fact sheet"),
            Some(d("2025-09-30")),
        )
        .unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].security_key, "name:target 2055 trust");
    assert_eq!(
        saved[0]
            .breakdown
            .iter()
            .map(|p| p.percent)
            .sum::<Decimal>(),
        Decimal::from(100)
    );

    let b2 = vec![
        cw("stock", Some("domestic"), 54),
        cw("stock", Some("international"), 36),
        cw("bond", Some("domestic"), 10),
    ];
    h.classify(
        &["name:target 2055 trust".into()],
        None,
        &b2,
        Some("401k fact sheet"),
        Some(d("2026-09-30")),
    )
    .unwrap();
    // Same date again replaces only that snapshot.
    let b2b = vec![
        cw("stock", Some("domestic"), 55),
        cw("stock", Some("international"), 35),
        cw("bond", None, 10),
    ];
    h.classify(
        &["name:target 2055 trust".into()],
        None,
        &b2b,
        Some("corrected"),
        Some(d("2026-09-30")),
    )
    .unwrap();
    // Ticker and CUSIP resolve too.
    h.classify(
        &["tmkt".into(), "222222222".into()],
        None,
        &[cw("stock", None, 100)],
        None,
        None,
    )
    .unwrap();

    let rows = alloc_rows(&repo);
    let today = Utc::now().date_naive().to_string();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0][0], serde_json::json!("cusip:111111111"));
    assert_eq!(rows[0][1], serde_json::json!(today));
    assert_eq!(rows[2][1], serde_json::json!("2025-09-30"));
    assert_eq!(rows[3][1], serde_json::json!("2026-09-30"));
    assert_eq!(rows[3][3], serde_json::json!("corrected"));
    // Stored sorted by (class, region), as fractions.
    assert_eq!(
        rows[3][2],
        serde_json::json!(
            r#"[{"asset_class":"bond","region":null,"weight":0.1},{"asset_class":"stock","region":"domestic","weight":0.55},{"asset_class":"stock","region":"international","weight":0.35}]"#
        )
    );
    let listed = h.allocation_snapshots().unwrap();
    assert_eq!(listed.len(), 4);
    assert_eq!(listed[3].breakdown[1].percent, Decimal::from(55));
    assert_eq!(listed[3].breakdown[1].region.as_deref(), Some("domestic"));

    // Clearing removes every date of that security only.
    assert_eq!(
        h.clear_classification(&["TARGET 2055 TRUST".into()])
            .unwrap(),
        2
    );
    assert_eq!(alloc_rows(&repo).len(), 2);
}

#[test]
fn classify_by_account_and_report_what_is_left() {
    let (_t, repo, h) = synced();
    let report = h.classification_report().unwrap();
    assert_eq!(report.classified_percent, Some(Decimal::ZERO));
    let order: Vec<_> = report
        .unclassified
        .iter()
        .map(|s| s.security_key.as_str())
        .collect();
    assert_eq!(
        order,
        vec![
            "name:target 2055 trust",
            "cusip:111111111",
            "cusip:222222222",
            "cusip:333333333"
        ]
    );
    assert_eq!(
        report.unclassified[0].accounts,
        vec!["Account 2002".to_string()]
    );

    let saved = h
        .classify(
            &[],
            Some("Account 2001"),
            &[cw("stock", Some("domestic"), 100)],
            None,
            None,
        )
        .unwrap();
    assert_eq!(saved.len(), 3);
    assert!(h
        .classify(
            &[],
            Some("Account 2003"),
            &[cw("stock", None, 100)],
            None,
            None
        )
        .unwrap_err()
        .to_string()
        .contains("no holdings"));
    // An old breakdown counts as classified but is reported stale.
    h.classify(
        &["TARGET 2055 TRUST".into()],
        None,
        &[cw("stock", None, 90), cw("bond", None, 10)],
        None,
        Some(Utc::now().date_naive() - Duration::days(400)),
    )
    .unwrap();
    let report = h.classification_report().unwrap();
    assert_eq!(report.classified_percent, Some(Decimal::from(100)));
    assert!(report.unclassified.is_empty());
    assert_eq!(report.stale.len(), 1);
    assert_eq!(report.stale[0].security_key, "name:target 2055 trust");
    assert_eq!(
        q(&repo, "SELECT count(*) FROM sys_allocation_snapshots"),
        vec![vec![serde_json::json!(4)]]
    );
}

#[test]
fn ambiguous_names_are_refused() {
    let (_t, repo) = repo_only();
    let a = "brokerage";
    save(
        &repo,
        a,
        &Utc::now().date_naive().to_string(),
        &snap(vec![
            pos("SAME NAME", Some("111111111"), "1"),
            pos("SAME NAME", Some("222222222"), "1"),
        ]),
    );
    let h = HoldingsService::new(repo.clone());
    let e = h
        .classify(
            &["same name".into()],
            None,
            &[cw("stock", None, 100)],
            None,
            None,
        )
        .unwrap_err();
    assert!(e.to_string().contains("matches several securities"), "{e}");
    h.classify(
        &["cusip:222222222".into()],
        None,
        &[cw("stock", None, 100)],
        None,
        None,
    )
    .unwrap();
}

/// A cookbook sql block, found by its first comment line.
fn cookbook_query(title: &str) -> String {
    let page = std::fs::read_to_string(
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/src/content/docs/ai-agents/query-cookbook.mdx"),
    )
    .unwrap();
    let start = page
        .find(&format!("-- {title}"))
        .unwrap_or_else(|| panic!("no cookbook query {title}"));
    let rest = &page[start..];
    // Up to the next comment-titled query or the end of the block.
    let end = rest[3..]
        .find("\n-- ")
        .map(|i| i + 3)
        .unwrap_or_else(|| rest.find("```").unwrap());
    rest[..end].to_string()
}

#[test]
fn cookbook_current_allocation_on_demo_data() {
    let dir = TempDir::new().unwrap();
    treeline_core::services::DemoService::new(dir.path())
        .enable()
        .unwrap();
    let repo = DuckDbRepository::new(&dir.path().join("demo.duckdb"), None).unwrap();
    let rows = q(
        &repo,
        &cookbook_query("Current allocation by asset class and region"),
    );
    let got: Vec<(String, String, String)> = rows
        .iter()
        .map(|r| {
            (
                r[1].as_str().unwrap().to_string(),
                r[2].as_str().unwrap_or("").to_string(),
                r[3].to_string(),
            )
        })
        .collect();
    // 2055 trust 89,432.70 uses its newer breakdown (54/36/7/3); VTI 36,000
    // domestic stock; SPAXX 4,323.15 cash; Apple 7,500 unclassified.
    let expect = |c: &str, r: &str, v: &str| (c.to_string(), r.to_string(), v.to_string());
    assert_eq!(
        got,
        vec![
            expect("stock", "domestic", "84293.66"),
            expect("stock", "international", "32195.77"),
            expect("unclassified", "", "7500.0"),
            expect("bond", "domestic", "6260.29"),
            expect("cash", "", "4323.15"),
            expect("bond", "international", "2682.98"),
        ]
    );
}

#[test]
fn cookbook_allocation_over_time_uses_the_breakdown_of_each_date() {
    let (_t, repo) = repo_only();
    let a = "brokerage";
    let fund = |q: &str| snap(vec![pos("TARGET FUND", None, q)]);
    // pos() values each unit at 1.00: Jan 100, Feb 100, Mar 100.
    save(&repo, a, "2026-01-31", &fund("100"));
    save(&repo, a, "2026-02-28", &fund("100"));
    save(&repo, a, "2026-03-31", &fund("100"));
    let part = |c: &str, w: i64| AllocationPart {
        asset_class: c.into(),
        region: None,
        weight: Decimal::new(w, 2),
    };
    let key = vec![(
        "name:target fund".to_string(),
        Some("TARGET FUND".to_string()),
    )];
    // First breakdown dated mid-February, a newer one in March.
    repo.save_allocation_snapshots(
        &key,
        d("2026-02-15"),
        &[part("stock", 90), part("bond", 10)],
        Some("t"),
    )
    .unwrap();
    repo.save_allocation_snapshots(
        &key,
        d("2026-03-15"),
        &[part("stock", 80), part("bond", 20)],
        Some("t"),
    )
    .unwrap();
    let rows = q(&repo, &cookbook_query("Allocation over time"));
    let got: Vec<(String, String, String)> = rows
        .iter()
        .map(|r| {
            (
                r[0].as_str().unwrap().to_string(),
                r[2].to_string(),
                r[3].to_string(),
            )
        })
        .collect();
    let row = |m: &str, s: &str, b: &str| (m.to_string(), s.to_string(), b.to_string());
    assert_eq!(
        got,
        vec![
            row("2026-01", "90.0", "10.0"), // before the first breakdown: uses the first
            row("2026-02", "90.0", "10.0"),
            row("2026-03", "80.0", "20.0"), // newer breakdown, older months unchanged
        ]
    );
}

#[test]
fn hub_merges_treat_a_breakdown_as_one_unit() {
    use diffy_duck::{DatabaseConfig, DiffOptions, Merge3Strategy};
    let t = TempDir::new().unwrap();
    let base = t.path().join("base.duckdb");
    {
        let repo = DuckDbRepository::new(&base, None).unwrap();
        repo.ensure_schema().unwrap();
    }
    let make = |name: &str| {
        let path = t.path().join(name);
        std::fs::copy(&base, &path).unwrap();
        let repo = DuckDbRepository::new(&path, None).unwrap();
        (path, repo)
    };
    let part = |c: &str, r: Option<&str>, w: i64| AllocationPart {
        asset_class: c.into(),
        region: r.map(String::from),
        weight: Decimal::new(w, 2),
    };
    let key = |k: &str| vec![(k.to_string(), None)];
    let day = d("2026-12-01");
    // Both sides classify the same fund the same day, differently.
    let (l, lr) = make("l.duckdb");
    lr.save_allocation_snapshots(
        &key("name:fund"),
        day,
        &[part("stock", None, 60), part("bond", None, 40)],
        Some("desktop"),
    )
    .unwrap();
    lr.save_allocation_snapshots(&key("ticker:AAA"), day, &[part("cash", None, 100)], None)
        .unwrap();
    let (h, hr) = make("h.duckdb");
    hr.save_allocation_snapshots(
        &key("name:fund"),
        day,
        &[
            part("stock", Some("domestic"), 54),
            part("stock", Some("international"), 36),
            part("bond", None, 10),
        ],
        Some("hub"),
    )
    .unwrap();
    drop((lr, hr));
    let cfg = |p: &std::path::Path| DatabaseConfig::new(p.to_string_lossy());
    let report =
        diffy_duck::diff3(&cfg(&base), &cfg(&l), &cfg(&h), &DiffOptions::default()).unwrap();
    assert_eq!(report.summary.total_conflicts, 1);
    let m = t.path().join("m.duckdb");
    std::fs::copy(&base, &m).unwrap();
    diffy_duck::merge3(&cfg(&m), &cfg(&l), &cfg(&h), &Merge3Strategy::AcceptB).unwrap();
    let repo = DuckDbRepository::new(&m, None).unwrap();
    let rows = q(&repo, "SELECT security_key, source, list_sum(list_transform(breakdown, b -> b.weight))::VARCHAR FROM sys_allocation_snapshots ORDER BY 1");
    let expected: Vec<Vec<serde_json::Value>> = vec![
        vec!["name:fund".into(), "hub".into(), "1.000000".into()],
        vec![
            "ticker:AAA".into(),
            serde_json::Value::Null,
            "1.000000".into(),
        ],
    ];
    assert_eq!(
        rows, expected,
        "one whole breakdown wins; never a mix summing past 1"
    );
}

#[test]
fn breakdowns_survive_encrypting_the_database() {
    use treeline_core::services::{BackupService, EncryptionService};
    let t = TempDir::new().unwrap();
    let db_path = t.path().join("treeline.duckdb");
    {
        let repo = DuckDbRepository::new(&db_path, None).unwrap();
        repo.ensure_schema().unwrap();
        let parts = vec![
            AllocationPart {
                asset_class: "stock".into(),
                region: Some("domestic".into()),
                weight: Decimal::new(9, 1),
            },
            AllocationPart {
                asset_class: "cash".into(),
                region: None,
                weight: Decimal::new(1, 1),
            },
        ];
        repo.save_allocation_snapshots(
            &[("name:o'brien fund".into(), Some("O'BRIEN FUND".into()))],
            d("2026-12-01"),
            &parts,
            Some("fact sheet"),
        )
        .unwrap();
    }
    let enc = EncryptionService::new(t.path().to_path_buf(), db_path.clone());
    let backups = BackupService::new(t.path().to_path_buf(), "treeline.duckdb".to_string());
    enc.encrypt("alloc-test-pwd", &backups).unwrap();
    let key = enc.derive_key_for_connection("alloc-test-pwd").unwrap();
    let repo = DuckDbRepository::new(&db_path, Some(&key)).unwrap();
    let snaps = repo.get_allocation_snapshots().unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].0, "name:o'brien fund");
    assert_eq!(
        snaps[0].3[0],
        AllocationPart {
            asset_class: "cash".into(),
            region: None,
            weight: Decimal::new(1, 1)
        }
    );
    assert_eq!(snaps[0].3[1].region.as_deref(), Some("domestic"));
}

#[test]
fn holdings_in_different_currencies_are_never_added_together() {
    let (_t, repo) = repo_only();
    let today = Utc::now().date_naive().to_string();
    repo.execute_sql(
        "INSERT INTO sys_accounts (account_id, name, currency) VALUES ('brokerage', 'Brokerage', 'USD')",
    )
    .unwrap();
    let in_currency = |name: &str, value: &str, currency: Option<&str>| Holding {
        currency: currency.map(String::from),
        ..pos(name, None, value)
    };
    // What a Canadian brokerage account can look like. One position doesn't say.
    let mut held = snap(vec![
        in_currency("SHOPIFY", "300", Some("CAD")),
        in_currency("CASH", "100", Some("CAD")),
        in_currency("APPLE", "50", Some("USD")),
        in_currency("OTHER", "150", None),
    ]);
    held.currency = None;
    save(&repo, "brokerage", &today, &held);
    let expected = |rows: &[(&str, &str, f64)]| -> Vec<Vec<serde_json::Value>> {
        rows.iter()
            .map(|(n, c, w)| vec![(*n).into(), (*c).into(), (*w).into()])
            .collect()
    };
    for view in ["holdings", "holdings_history"] {
        assert_eq!(
            q(
                &repo,
                &format!("SELECT name, currency, weight::DOUBLE FROM {view} ORDER BY name")
            ),
            expected(&[
                ("APPLE", "USD", 0.25),
                ("CASH", "CAD", 0.25),
                ("OTHER", "USD", 0.75),
                ("SHOPIFY", "CAD", 0.75),
            ]),
            "{view}"
        );
    }

    let h = HoldingsService::new(repo.clone());
    h.classify(
        &["SHOPIFY".into()],
        None,
        &[cw("stock", None, 100)],
        None,
        None,
    )
    .unwrap();
    let report = h.classification_report().unwrap();
    assert_eq!(
        (report.total_value, report.classified_percent),
        (None, None)
    );
    let by: Vec<_> = report
        .by_currency
        .iter()
        .map(|c| (c.currency.as_str(), c.total_value, c.classified_percent))
        .collect();
    assert_eq!(
        by,
        [
            ("CAD", Decimal::from(400), Decimal::from(75)),
            ("USD", Decimal::from(200), Decimal::ZERO)
        ]
    );
    let left: Vec<_> = report
        .unclassified
        .iter()
        .map(|s| (s.name.as_deref().unwrap(), s.currency.as_str()))
        .collect();
    assert_eq!(left, [("CASH", "CAD"), ("OTHER", "USD"), ("APPLE", "USD")]);
}
