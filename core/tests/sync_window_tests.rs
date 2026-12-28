//! Nothing the bank has may be left out, however long an account was away and whatever
//! else is in the database.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use chrono::{Duration, NaiveDate, Utc};
use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::services::{SyncService, TransactionFields, TransactionService};

/// A made-up Lunch Flow with two accounts, 1 and 2
#[derive(Default)]
struct Bank {
    /// Account, id and day
    transactions: Vec<(u32, String, NaiveDate)>,
    disconnected: HashSet<u32>,
}

impl Bank {
    fn answer(&self, target: &str) -> Option<serde_json::Value> {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
        if parts == ["accounts"] {
            let account = |id| serde_json::json!({"id": id, "name": format!("Account {id}"), "institution_name": "Bank", "currency": "USD", "status": "ACTIVE"});
            return Some(serde_json::json!({"accounts": [account(1), account(2)], "total": 2}));
        }
        let number: u32 = parts[1].parse().unwrap();
        if self.disconnected.contains(&number) {
            return None;
        }
        if parts[2] == "balance" {
            return Some(serde_json::json!({"balance": {"amount": 1.0, "currency": "USD"}}));
        }
        let asked = |name: &str| -> NaiveDate {
            let value = query.split('&').find_map(|p| p.strip_prefix(name));
            value.unwrap().parse().unwrap()
        };
        let (from, to) = (asked("from="), asked("to="));
        let transactions: Vec<_> = self
            .transactions
            .iter()
            .filter(|(account, _, day)| *account == number && (from..=to).contains(day))
            .map(|(_, id, day)| serde_json::json!({"id": id, "accountId": number, "amount": -1.0, "currency": "USD", "date": day.to_string(), "merchant": "Shop", "description": id, "isPending": false}))
            .collect();
        Some(serde_json::json!({"total": transactions.len(), "transactions": transactions}))
    }

    fn open(bank: Arc<Mutex<Bank>>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let request = lines.next().unwrap().unwrap();
                lines.find(|line| line.as_ref().is_ok_and(|l| l.is_empty()));
                let target = request.split_whitespace().nth(1).unwrap();
                let (status, body) = match bank.lock().unwrap().answer(target) {
                    Some(body) => ("200 OK", body.to_string()),
                    None => ("503 Service Unavailable", String::new()),
                };
                let length = body.len();
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}");
            }
        });
        url
    }
}

struct Treeline {
    bank: Arc<Mutex<Bank>>,
    repo: Arc<DuckDbRepository>,
    sync: SyncService,
    _dir: TempDir,
}

fn day(ago: i64) -> NaiveDate {
    Utc::now().date_naive() - Duration::days(ago)
}

impl Treeline {
    /// Synced 30 days ago, when both accounts had a transaction.
    fn new() -> Self {
        let bank = Arc::new(Mutex::new(Bank::default()));
        let dir = TempDir::new().unwrap();
        let repo = DuckDbRepository::new(&dir.path().join("treeline.duckdb"), None).unwrap();
        repo.ensure_schema().unwrap();
        let repo = Arc::new(repo);
        let sync = SyncService::new(repo.clone(), dir.path().to_path_buf());
        let url = Bank::open(bank.clone());
        sync.setup_lunchflow("key", Some(&url)).unwrap();
        let treeline = Self {
            bank,
            repo,
            sync,
            _dir: dir,
        };
        treeline.bank_has(1, 30);
        treeline.bank_has(2, 30);
        treeline.sync();
        let then = day(30);
        let back = format!("UPDATE sys_account_syncs SET last_synced_at = '{then}'");
        treeline.repo.execute_sql(&back).unwrap();
        treeline
    }

    fn bank_has(&self, account: u32, days_ago: i64) {
        let id = format!("{account}, {days_ago} days ago");
        let transactions = &mut self.bank.lock().unwrap().transactions;
        transactions.push((account, id, day(days_ago)));
    }

    fn sync(&self) {
        self.sync.sync(None, false, false, None).unwrap();
    }

    fn all_there(&self) {
        let rows = self
            .repo
            .execute_query("SELECT lf_id FROM sys_transactions WHERE lf_id IS NOT NULL ORDER BY 1");
        let there: Vec<String> = rows
            .unwrap()
            .rows
            .iter()
            .map(|r| r[0].as_str().unwrap().to_string())
            .collect();
        let bank = self.bank.lock().unwrap();
        let mut sent: Vec<String> = bank.transactions.iter().map(|t| t.1.clone()).collect();
        sent.sort();
        assert_eq!(there, sent);
    }
}

#[test]
fn an_account_that_was_disconnected_continues_where_it_stopped() {
    let treeline = Treeline::new();
    treeline.bank.lock().unwrap().disconnected.insert(1);
    treeline.bank_has(1, 20);
    treeline.bank_has(2, 1);
    treeline.sync();
    treeline.bank.lock().unwrap().disconnected.clear();
    treeline.sync();
    treeline.all_there();
}

#[test]
fn rent_thats_due_next_month_doesnt_stop_the_bank() {
    let treeline = Treeline::new();
    let accounts = treeline.repo.get_accounts().unwrap();
    let rent = TransactionFields {
        description: Some("Rent".to_string()),
        notes: None,
        amount: (-1000).into(),
        transaction_date: day(-30),
        tags: vec![],
    };
    let transactions = TransactionService::new(treeline.repo.clone());
    transactions.add(&accounts[0].id, rent).unwrap();
    treeline.bank_has(1, 2);
    treeline.bank_has(2, 1);
    treeline.sync();
    treeline.all_there();
}

/// A device with an older version doesn't know this table. If it gets it in a merge, it
/// makes one without the default and without NOT NULL.
#[test]
fn a_table_that_an_older_version_made_gets_complete_rows() {
    let dir = tempfile::TempDir::new().unwrap();
    let repo = DuckDbRepository::new(&dir.path().join("treeline.duckdb"), None).unwrap();
    repo.ensure_schema().unwrap();
    for sql in [
        "DROP TABLE sys_account_syncs",
        "CREATE TABLE sys_account_syncs (account_id VARCHAR PRIMARY KEY, last_synced_at TIMESTAMP, created_at TIMESTAMP)",
    ] {
        repo.execute_sql(sql).unwrap();
    }
    for _ in 0..2 {
        repo.set_synced_until(&[("a".to_string(), chrono::Utc::now())])
            .unwrap();
    }
    let rows = repo.execute_query(
        "SELECT count(*) FROM sys_account_syncs
         WHERE last_synced_at IS NOT NULL AND abs(epoch(created_at) - epoch(last_synced_at)) < 60",
    );
    assert_eq!(rows.unwrap().rows, vec![vec![serde_json::json!(1)]]);
}
