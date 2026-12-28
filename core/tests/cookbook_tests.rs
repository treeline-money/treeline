//! The query cookbook (docs/src/content/docs/ai-agents/query-cookbook.mdx)
//! promises that every SQL block on the page runs against the demo database.
//! This test extracts each ```sql block from the page and runs it, so the
//! docs can't drift from the schema.

use std::path::PathBuf;
use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::services::DemoService;

fn cookbook_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../docs/src/content/docs/ai-agents/query-cookbook.mdx")
}

fn extract_sql_blocks(markdown: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in markdown.lines() {
        match &mut current {
            None if line.trim() == "```sql" => current = Some(String::new()),
            Some(block) if line.trim() == "```" => {
                blocks.push(std::mem::take(block));
                current = None;
            }
            Some(block) => {
                block.push_str(line);
                block.push('\n');
            }
            None => {}
        }
    }
    blocks
}

#[test]
fn every_cookbook_query_runs_against_the_demo_database() {
    let markdown =
        std::fs::read_to_string(cookbook_path()).expect("cookbook page exists at documented path");
    let blocks = extract_sql_blocks(&markdown);
    assert!(
        blocks.len() >= 10,
        "expected the cookbook to contain at least 10 sql blocks, found {}",
        blocks.len()
    );

    let dir = TempDir::new().unwrap();
    DemoService::new(dir.path()).enable().unwrap();
    let repo = DuckDbRepository::new(&dir.path().join("demo.duckdb"), None).unwrap();

    let mut empty = Vec::new();
    for (i, sql) in blocks.iter().enumerate() {
        // The month-setup INSERT is a write, so it goes through the write path.
        // Demo data already includes the current budget month, so its guard
        // makes it a no-op — it must still parse and execute cleanly.
        if sql.trim_start().to_ascii_uppercase().starts_with("INSERT") {
            repo.execute_sql(sql).unwrap_or_else(|e| {
                panic!("cookbook write #{} failed: {}\n---\n{}", i + 1, e, sql)
            });
            continue;
        }
        let result = repo
            .execute_query(sql)
            .unwrap_or_else(|e| panic!("cookbook query #{} failed: {}\n---\n{}", i + 1, e, sql));
        if result.row_count == 0 {
            empty.push(i + 1);
        }
    }

    // Demo data is generated relative to today, so nearly every query should
    // return rows. The untagged-transactions queue is legitimately empty on
    // demo data; anything beyond that means a query stopped matching reality.
    assert!(
        empty.len() <= 1,
        "cookbook queries returned no rows (1-indexed): {:?}",
        empty
    );
}

/// The page's block that starts with this comment
fn block(first_line: &str) -> String {
    let markdown = std::fs::read_to_string(cookbook_path()).unwrap();
    let mut blocks = extract_sql_blocks(&markdown).into_iter();
    blocks.find(|b| b.starts_with(first_line)).unwrap()
}

#[test]
fn what_changed_since_finds_each_kind_of_change() {
    use chrono::NaiveDate;
    use std::sync::Arc;
    use treeline_core::services::{SplitPart, TagChange, TransactionFields, TransactionService};

    let dir = TempDir::new().unwrap();
    let repo = DuckDbRepository::new(&dir.path().join("treeline.duckdb"), None).unwrap();
    repo.ensure_schema().unwrap();
    repo.execute_sql("INSERT INTO sys_accounts (account_id, name) VALUES ('a', 'Checking')")
        .unwrap();
    let repo = Arc::new(repo);
    let transactions = TransactionService::new(repo.clone());
    let fields = |description: &str| TransactionFields {
        description: Some(description.into()),
        notes: None,
        amount: (-10).into(),
        transaction_date: NaiveDate::from_ymd_opt(2026, 5, 4).unwrap(),
        tags: vec![],
    };
    let add = |description: &str| transactions.add("a", fields(description)).unwrap().id;
    let half = |description: &str| SplitPart {
        description: Some(description.into()),
        amount: (-5).into(),
    };
    let ids = ["same", "tagged", "deleted", "split", "long gone", "wrong"].map(add);
    transactions.delete(&[ids[4].clone()]).unwrap();
    repo.execute_sql(
        "UPDATE sys_transactions SET created_at = '2026-05-04', updated_at = '2026-05-04',
             deleted_at = CASE WHEN deleted_at IS NOT NULL THEN TIMESTAMP '2026-05-04' END",
    )
    .unwrap();

    let change = TagChange {
        transaction_id: ids[1].clone(),
        tags: vec!["food".into()],
    };
    transactions.set_tags(&[change]).unwrap();
    transactions.delete(&[ids[2].clone()]).unwrap();
    transactions.edit(&ids[5], &fields("edited")).unwrap();
    transactions
        .split(&ids[3], &[half("one"), half("two")])
        .unwrap();
    add("new");
    let gone = add("added and deleted again");
    transactions.delete(&[gone]).unwrap();

    let found = repo
        .execute_query(&block("-- Transactions that are new"))
        .unwrap();
    let mut found: Vec<String> = found
        .rows
        .iter()
        .map(|r| format!("{}: {}", r[0].as_str().unwrap(), r[3].as_str().unwrap()))
        .collect();
    found.sort();
    let expected = [
        "changed: edited",
        "changed: tagged",
        "deleted: deleted",
        "new: new",
        "new: one",
        "new: two",
        "split: split",
    ];
    assert_eq!(found, expected);

    // Putting it back together
    repo.execute_sql(
        "UPDATE sys_transactions SET created_at = '2026-05-04', updated_at = '2026-05-04',
             deleted_at = CASE WHEN deleted_at IS NOT NULL THEN TIMESTAMP '2026-05-04' END",
    )
    .unwrap();
    transactions.unsplit(&ids[3]).unwrap();
    let found = repo
        .execute_query(&block("-- Transactions that are new"))
        .unwrap();
    let mut found: Vec<String> = found
        .rows
        .iter()
        .map(|r| format!("{}: {}", r[0].as_str().unwrap(), r[3].as_str().unwrap()))
        .collect();
    found.sort();
    assert_eq!(found, ["changed: split", "deleted: one", "deleted: two"]);

    repo.execute_sql(
        "INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source)
         VALUES ('1', 'a', 100, '2026-05-04 23:59:59', 'manual')",
    )
    .unwrap();
    let moved = block("-- Accounts whose balance moved");
    assert_eq!(repo.execute_query(&moved).unwrap().row_count, 0);
    repo.execute_sql(
        "INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source)
         VALUES ('2', 'a', 75, now()::TIMESTAMP, 'manual')",
    )
    .unwrap();
    let rows = repo.execute_query(&moved).unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][3].as_f64(), Some(-25.0));
}

/// The page's first block after this heading
fn recipe(heading: &str) -> String {
    let markdown = std::fs::read_to_string(cookbook_path()).unwrap();
    let after = markdown.split(&format!("\n## {heading}\n")).nth(1).unwrap();
    extract_sql_blocks(after).remove(0)
}

#[test]
fn net_worth_never_adds_different_currencies() {
    let dir = TempDir::new().unwrap();
    let repo = DuckDbRepository::new(&dir.path().join("treeline.duckdb"), None).unwrap();
    repo.ensure_schema().unwrap();
    repo.execute_sql(
        "INSERT INTO sys_accounts (account_id, name, classification, currency) VALUES
             ('usd', 'Checking', 'asset', 'USD'), ('card', 'Card', 'liability', 'USD'),
             ('eur', 'N26', 'asset', 'EUR'), ('brl', 'Nubank', 'asset', 'BRL');
         INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source)
         SELECT uuid(), * FROM (VALUES
             ('usd', 900, TIMESTAMP '2026-04-10'), ('usd', 1000, TIMESTAMP '2026-05-10'),
             ('card', -300, TIMESTAMP '2026-05-11'),
             ('eur', 5000, TIMESTAMP '2026-04-20'),
             ('brl', 9000, TIMESTAMP '2026-05-02'), ('brl', 10000.5, TIMESTAMP '2026-05-20')
         ) AS v(account_id, balance, snapshot_time) CROSS JOIN (SELECT 'manual')",
    )
    .unwrap();
    let rows = |heading: &str| -> Vec<String> {
        let result = repo.execute_query(&recipe(heading)).unwrap();
        let text = |v: &serde_json::Value| {
            v.as_str()
                .map_or(v.to_string(), |s| s[..7.min(s.len())].into())
        };
        let rows = result.rows.iter();
        rows.map(|row| row.iter().map(text).collect::<Vec<_>>().join(" "))
            .collect()
    };
    assert_eq!(
        rows("Net worth right now"),
        ["BRL 10000.5", "EUR 5000.0", "USD 700.0"]
    );
    assert_eq!(
        rows("Net worth over time"),
        [
            "2026-04 EUR 5000.0",
            "2026-04 USD 900.0",
            "2026-05 BRL 10000.5",
            "2026-05 EUR 5000.0",
            "2026-05 USD 700.0",
        ]
    );
}

#[test]
fn cookbook_net_worth_matches_demo_snapshots() {
    let dir = TempDir::new().unwrap();
    DemoService::new(dir.path()).enable().unwrap();
    let repo = DuckDbRepository::new(&dir.path().join("demo.duckdb"), None).unwrap();

    // The cookbook's first query: latest snapshot per account, raw sum.
    let cookbook = repo
        .execute_query(
            "WITH latest AS (
               SELECT account_id, balance FROM balance_snapshots
               QUALIFY ROW_NUMBER() OVER (PARTITION BY account_id ORDER BY snapshot_time DESC) = 1
             ) SELECT SUM(balance) FROM latest",
        )
        .unwrap();

    // Independent arithmetic: assets minus liability magnitudes, computed from
    // the same latest snapshots but with explicit classification handling.
    // Liability balances are stored negative, so the two must agree — this
    // pins the sign convention the cookbook documents.
    let by_class = repo
        .execute_query(
            "WITH latest AS (
               SELECT account_id, balance FROM balance_snapshots
               QUALIFY ROW_NUMBER() OVER (PARTITION BY account_id ORDER BY snapshot_time DESC) = 1
             )
             SELECT SUM(CASE WHEN a.classification = 'asset' THEN l.balance ELSE 0 END)
                  - SUM(CASE WHEN a.classification = 'liability' THEN ABS(l.balance) ELSE 0 END)
             FROM latest l JOIN accounts a USING (account_id)",
        )
        .unwrap();

    let net = cookbook.rows[0][0].as_f64().unwrap();
    let expected = by_class.rows[0][0].as_f64().unwrap();
    assert!(
        (net - expected).abs() < 0.01,
        "cookbook net worth {} != classification-based {}",
        net,
        expected
    );
}
