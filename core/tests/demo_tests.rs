//! The demo, as somebody sees it who tries Treeline and comes back to it later

use std::sync::Arc;

use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::services::{DemoService, SyncService};

struct Demo {
    dir: TempDir,
    repo: Arc<DuckDbRepository>,
}

impl Demo {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        DemoService::new(dir.path()).enable().unwrap();
        let repo = DuckDbRepository::new(&dir.path().join("demo.duckdb"), None).unwrap();
        Self {
            repo: Arc::new(repo),
            dir,
        }
    }

    fn sync(&self) {
        let sync = SyncService::new(self.repo.clone(), self.dir.path().to_path_buf());
        let result = sync.sync(None, false, false, None).unwrap();
        assert!(result.results.iter().all(|r| r.error.is_none()));
    }

    fn rows(&self, sql: &str) -> Vec<Vec<serde_json::Value>> {
        self.repo.execute_query(sql).unwrap().rows
    }

    fn transactions(&self) -> Vec<Vec<serde_json::Value>> {
        self.rows(
            "SELECT transaction_date::VARCHAR, account_id, amount::VARCHAR, description
             FROM sys_transactions ORDER BY ALL",
        )
    }
}

/// The app syncs when it's opened, and that used to add three months a second time.
#[test]
fn opening_the_demo_again_adds_nothing() {
    let demo = Demo::new();
    let before = demo.transactions();
    let balances = "SELECT count(*) FROM sys_balance_snapshots";
    let count = demo.rows(balances);
    demo.sync();
    demo.sync();
    assert_eq!(demo.transactions(), before);
    assert_eq!(demo.rows(balances), count);
}

#[test]
fn the_days_since_are_added_as_if_they_had_always_been_there() {
    let demo = Demo::new();
    let before = demo.transactions();
    for (table, day) in [
        ("sys_transactions", "transaction_date"),
        ("sys_balance_snapshots", "snapshot_time"),
    ] {
        let delete = format!(
            "DELETE FROM {table} WHERE {day} > (SELECT max({day}) FROM {table}) - INTERVAL 10 DAY"
        );
        demo.repo.execute_sql(&delete).unwrap();
    }
    assert!(demo.transactions().len() < before.len());
    demo.sync();
    assert_eq!(demo.transactions(), before);
    let days = "SELECT count(*), count(DISTINCT (account_id, snapshot_time::DATE)) FROM sys_balance_snapshots";
    assert_eq!(demo.rows(days), vec![vec![serde_json::json!(1080); 2]]);
}

#[test]
fn investments_grow_without_wild_swings() {
    let demo = Demo::new();
    let swings = demo.rows(
        "SELECT account_id FROM (
             SELECT s.account_id, s.balance::DOUBLE AS balance,
                    max(s.balance::DOUBLE) OVER (PARTITION BY s.account_id ORDER BY s.snapshot_time) AS highest
             FROM sys_balance_snapshots s JOIN sys_accounts a USING (account_id)
             WHERE a.account_type = 'investment'
         ) GROUP BY 1 HAVING min(balance / highest) < 0.9",
    );
    assert!(swings.is_empty(), "{swings:?}");
    let growth = demo.rows(
        "SELECT arg_max(s.balance, snapshot_time) > arg_min(s.balance, snapshot_time)
         FROM sys_balance_snapshots s JOIN sys_accounts a USING (account_id)
         WHERE a.account_type = 'investment' GROUP BY s.account_id",
    );
    assert_eq!(growth, vec![vec![serde_json::json!(true)]; 2]);
}
