//! Syncs with a made-up SimpleFIN. Like the real one, it warns if it's asked for more
//! than 45 days at once, and has what the banks had when it last asked them.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use chrono::{Duration, NaiveDate, Utc};
use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::services::SyncService;

fn day(ago: i64) -> NaiveDate {
    Utc::now().date_naive() - Duration::days(ago)
}

struct Account {
    id: &'static str,
    /// Days since SimpleFIN last got something from the bank
    updated: i64,
    needs_sign_in: bool,
    /// How many days ago each transaction was
    transactions: Vec<i64>,
}

#[derive(Default)]
struct Bank {
    accounts: Vec<Account>,
    /// For how many days it was asked for transactions, one for each request
    asked: Vec<i64>,
}

impl Bank {
    fn answer(&mut self, target: &str) -> serde_json::Value {
        let number = |name: &str| -> Option<i64> {
            let value = target.split(['?', '&']).find_map(|p| p.strip_prefix(name));
            value.map(|v| v.parse().unwrap())
        };
        let time = |ago: i64| day(ago).and_hms_opt(12, 0, 0).unwrap().and_utc();
        let mut problems = Vec::new();
        let range = number("start-date=").zip(number("end-date="));
        if let Some((from, to)) = range {
            let days = (to - from + 1) / 86400;
            self.asked.push(days);
            if days > 45 {
                let message = "Requested date range exceeds recommended range of 45 days. In the future, this may be capped.";
                problems.push(serde_json::json!({"code": "gen.api", "msg": message}));
            }
        }
        let mut accounts = Vec::new();
        for account in &self.accounts {
            let (id, updated) = (account.id, account.updated);
            if account.needs_sign_in {
                problems.push(
                    serde_json::json!({"code": "con.auth", "msg": "Sign in again", "conn_id": id}),
                );
            }
            let there = account.transactions.iter().filter(|ago| **ago >= updated);
            let transactions: Vec<_> = there
                .filter(|ago| range.is_some_and(|(from, to)| (from..=to).contains(&time(**ago).timestamp())))
                .map(|ago| serde_json::json!({"id": format!("{id} {}", day(*ago)), "posted": time(*ago).timestamp(), "amount": "-1.00", "description": "Shop"}))
                .collect();
            accounts.push(serde_json::json!({
                "id": id, "name": id, "conn_id": id, "currency": "USD", "balance": "5.00",
                "balance-date": time(updated).timestamp().min(Utc::now().timestamp()), "transactions": transactions
            }));
        }
        let connections: Vec<_> = self
            .accounts
            .iter()
            .map(|a| serde_json::json!({"conn_id": a.id, "name": format!("Bank of {}", a.id)}))
            .collect();
        serde_json::json!({"errlist": problems, "connections": connections, "accounts": accounts})
    }
}

struct Treeline {
    bank: Arc<Mutex<Bank>>,
    repo: Arc<DuckDbRepository>,
    sync: SyncService,
    _dir: TempDir,
}

impl Treeline {
    fn new(accounts: Vec<Account>) -> Self {
        let bank = Arc::new(Mutex::new(Bank {
            accounts,
            ..Default::default()
        }));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://me:secret@{}", listener.local_addr().unwrap());
        let answering = bank.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let request = lines.next().unwrap().unwrap();
                lines.find(|line| line.as_ref().is_ok_and(|l| l.is_empty()));
                let target = request.split_whitespace().nth(1).unwrap();
                let body = answering.lock().unwrap().answer(target).to_string();
                let length = body.len();
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}");
            }
        });
        let dir = TempDir::new().unwrap();
        let repo = DuckDbRepository::new(&dir.path().join("treeline.duckdb"), None).unwrap();
        repo.ensure_schema().unwrap();
        let settings = serde_json::json!({"accessUrl": url});
        repo.upsert_integration("simplefin", &settings).unwrap();
        let repo = Arc::new(repo);
        Self {
            sync: SyncService::new(repo.clone(), dir.path().to_path_buf()),
            bank,
            repo,
            _dir: dir,
        }
    }

    /// Sync, and return the warnings.
    fn sync(&self, lookback_days: Option<i64>) -> Vec<String> {
        self.bank.lock().unwrap().asked.clear();
        let result = self.sync.sync(None, false, false, lookback_days);
        result.unwrap().results.remove(0).provider_warnings
    }

    fn change(&self, account: usize, change: impl Fn(&mut Account)) {
        change(&mut self.bank.lock().unwrap().accounts[account]);
    }

    fn asked(&self) -> Vec<i64> {
        self.bank.lock().unwrap().asked.clone()
    }

    fn sql(&self, sql: &str) {
        self.repo.execute_sql(sql).unwrap();
    }

    fn value(&self, sql: &str) -> serde_json::Value {
        self.repo.execute_query(sql).unwrap().rows[0][0].clone()
    }

    /// As if everything was fine until some days ago
    fn last_complete(&self, account: &str, days_ago: i64) {
        let until = day(days_ago);
        self.sql(&format!(
            "DELETE FROM sys_transactions WHERE posted_date > '{until}' AND sf_id LIKE '{account}%'"
        ));
        self.sql(&format!(
            "UPDATE sys_account_syncs SET last_synced_at = '{until}'
             WHERE account_id IN (SELECT account_id FROM sys_accounts WHERE sf_id = '{account}')"
        ));
    }

    fn everything_is_there(&self) {
        let bank = self.bank.lock().unwrap();
        let sent: usize = bank.accounts.iter().map(|a| a.transactions.len()).sum();
        let there = self.value("SELECT count(*) FROM sys_transactions");
        assert_eq!(there, sent);
    }
}

fn account(id: &'static str, transactions: &[i64]) -> Account {
    Account {
        id,
        updated: 0,
        needs_sign_in: false,
        transactions: transactions.to_vec(),
    }
}

#[test]
fn quiet_accounts_dont_make_every_sync_a_long_one() {
    let accounts = vec![
        account("Checking", &[1, 3, 50, 80]),
        account("Savings", &[70]),
        account("House", &[]),
    ];
    let treeline = Treeline::new(accounts);
    assert_eq!(treeline.sync(None), [""; 0]);
    assert_eq!(treeline.asked(), [45, 45]);
    treeline.everything_is_there();

    treeline.sql("UPDATE sys_integrations SET last_synced_at = NULL");
    treeline.change(0, |checking| checking.transactions.push(0));
    assert_eq!(treeline.sync(None), [""; 0]);
    assert_eq!(treeline.asked(), [8]);
    treeline.everything_is_there();
    let synced = treeline.value("SELECT last_synced_at IS NOT NULL FROM sys_integrations");
    assert_eq!(synced, true);
}

#[test]
fn what_an_older_version_left_out_comes_with_the_first_sync() {
    let accounts = vec![account("Checking", &[70, 40, 2]), account("Savings", &[80])];
    let treeline = Treeline::new(accounts);
    treeline.sync(None);
    treeline.sql("DELETE FROM sys_account_syncs");
    let lost = format!(
        "DELETE FROM sys_transactions WHERE posted_date = '{}'",
        day(40)
    );
    treeline.sql(&lost);
    assert_eq!(treeline.sync(None), [""; 0]);
    assert_eq!(treeline.asked(), [45, 45]);
    treeline.everything_is_there();
    treeline.sync(None);
    assert_eq!(treeline.asked(), [8]);
}

#[test]
fn a_bank_to_sign_in_to_again_catches_up_and_doesnt_slow_down_the_others() {
    let accounts = vec![
        account("Checking", &[1, 3]),
        account("Visa", &[75, 40, 15, 2]),
    ];
    let treeline = Treeline::new(accounts);
    treeline.sync(None);
    treeline.last_complete("Visa", 60);
    treeline.change(1, |visa| (visa.needs_sign_in, visa.updated) = (true, 60));
    for _ in 0..2 {
        assert_eq!(treeline.sync(None), ["Sign in again"]);
        assert_eq!(treeline.asked(), [8]);
    }
    treeline.change(1, |visa| (visa.needs_sign_in, visa.updated) = (false, 0));
    assert_eq!(treeline.sync(None), [""; 0]);
    assert_eq!(treeline.asked(), [45, 23]);
    treeline.everything_is_there();
    treeline.sync(None);
    assert_eq!(treeline.asked(), [8]);
}

#[test]
fn a_new_account_gets_everything_even_if_its_bank_has_a_problem() {
    let accounts = vec![account("Checking", &[1]), account("Visa", &[75, 40, 2])];
    let treeline = Treeline::new(accounts);
    treeline.sync(None);
    // Removed by hand, or added at SimpleFIN later
    let visa = treeline.value("SELECT account_id FROM sys_accounts WHERE sf_id = 'Visa'");
    let visa = visa.as_str().unwrap();
    treeline.repo.delete_account(visa).unwrap();
    treeline.change(1, |visa| visa.needs_sign_in = true);
    treeline.sync(None);
    assert_eq!(treeline.asked(), [45, 45]);
    treeline.everything_is_there();
    treeline.sync(None);
    assert_eq!(treeline.asked(), [8]);
}

/// Off for a while and then on again, or a backup was restored from when it was on
#[test]
fn what_simplefin_has_doesnt_wait_until_the_bank_works_again() {
    let accounts = vec![account("Checking", &[1]), account("Visa", &[25, 12, 2])];
    let treeline = Treeline::new(accounts);
    treeline.sync(None);
    treeline.last_complete("Visa", 30);
    treeline.change(1, |visa| (visa.needs_sign_in, visa.updated) = (true, 10));
    treeline.sync(None);
    assert_eq!(treeline.asked(), [38]);
    let there = "SELECT count(*) FROM sys_transactions WHERE sf_id LIKE 'Visa%'";
    assert_eq!(treeline.value(there), 2);
    treeline.change(1, |visa| (visa.needs_sign_in, visa.updated) = (false, 0));
    treeline.sync(None);
    treeline.everything_is_there();
}

#[test]
fn a_bank_that_falls_behind_without_saying_so_catches_up() {
    let accounts = vec![account("Checking", &[1]), account("Visa", &[25, 12, 2])];
    let treeline = Treeline::new(accounts);
    treeline.sync(None);
    treeline.last_complete("Visa", 20);
    treeline.change(1, |visa| visa.updated = 20);
    treeline.sync(None);
    treeline.change(1, |visa| visa.updated = 0);
    treeline.sync(None);
    treeline.everything_is_there();
}

#[test]
fn an_account_that_isnt_at_the_bank_anymore_is_left_alone() {
    let accounts = vec![account("Checking", &[1]), account("Old", &[60])];
    let treeline = Treeline::new(accounts);
    treeline.sync(None);
    treeline.last_complete("Old", 60);
    treeline.bank.lock().unwrap().accounts.pop();
    treeline.sync(None);
    assert_eq!(treeline.asked(), [8]);
}

#[test]
fn a_short_lookback_doesnt_hide_what_came_before_it() {
    let treeline = Treeline::new(vec![account("Checking", &[30, 12, 1])]);
    treeline.sync(None);
    treeline.last_complete("Checking", 20);
    treeline.sync(Some(2));
    treeline.sync(None);
    treeline.everything_is_there();
    let until = treeline.value("SELECT last_synced_at::DATE::VARCHAR FROM sys_account_syncs");
    assert_eq!(until, day(0).to_string());
}

/// Many banks only have something new now and then. Until then they send the same again.
#[test]
fn the_same_balance_is_saved_once() {
    let mut checking = account("Checking", &[]);
    checking.updated = 2;
    let treeline = Treeline::new(vec![checking]);
    let balances = "SELECT count(*) FROM sys_balance_snapshots";
    for _ in 0..3 {
        treeline.sync(None);
    }
    assert_eq!(treeline.value(balances), 1);

    // Something else is the latest now, for the same time. So the bank's counts again.
    treeline.sql(
        "INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source, created_at)
         SELECT 'other', account_id, 7, snapshot_time, 'sync', now()::TIMESTAMP + INTERVAL 1 DAY FROM sys_balance_snapshots",
    );
    treeline.sync(None);
    assert_eq!(treeline.value(balances), 3);

    treeline.sql("DELETE FROM sys_balance_snapshots WHERE snapshot_id = 'other'");
    treeline.change(0, |checking| checking.updated = 1);
    treeline.sync(None);
    assert_eq!(
        treeline.value(balances),
        3,
        "The same amount a day later is new"
    );
}
