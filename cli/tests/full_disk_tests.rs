//! A disk that's full in the middle of a save: nothing that was there is lost.
//!
//! Instead of filling a disk, the system refuses to make a file larger than a limit.
//! To `tl`, that's the same: writing fails.
#![cfg(unix)]

mod common;

use common::Treeline;

const ALL: &str =
    "SELECT count(*) || ' ' || sum(amount) || ' ' || (SELECT count(*) FROM sys_accounts)
     FROM sys_transactions WHERE description != 'New'";

#[test]
fn nothing_is_lost_on_a_full_disk() {
    let tl = Treeline::new();
    tl.tl(&["status"]);
    tl.tl(&[
        "query",
        "--allow-writes",
        "INSERT INTO sys_accounts (account_id, name) VALUES ('a', 'Checking')",
    ]);
    tl.tl(&[
        "query",
        "--allow-writes",
        "INSERT INTO sys_transactions
             (transaction_id, account_id, amount, description, transaction_date, posted_date)
         SELECT uuid(), 'a', -i, 'Shop ' || i, DATE '2026-01-01', DATE '2026-01-01'
         FROM range(3000) t(i)",
    ]);
    let csv = tl.path().join("new.csv");
    std::fs::write(&csv, "Date,Amount,Description\n2026-05-01,-5,New\n").unwrap();
    let before = tl.value(ALL);
    let size = std::fs::metadata(tl.path().join("treeline.duckdb"))
        .unwrap()
        .len();

    let mut failed = 0;
    for part in 1..=12 {
        for args in [
            vec!["import", csv.to_str().unwrap(), "--account", "Checking"],
            vec!["compact"],
        ] {
            let out = tl.on_a_full_disk(size * part / 10, &args);
            failed += !out.status.success() as usize;
            assert_eq!(tl.value(ALL), before, "{args:?}, {part} of 10: {out:?}");
        }
        let left_over: Vec<_> = std::fs::read_dir(tl.path())
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.contains(".tmp") || name.contains(".new"))
            .collect();
        assert_eq!(left_over, [""; 0], "{part} of 10");
    }
    assert!(failed > 0, "the limit did nothing");
}

/// It can't be made then. But with enough space again, it has to work.
#[test]
fn a_new_database_on_a_full_disk() {
    let mut failed = 0;
    for blocks in [1, 8, 16, 23, 24, 25, 32, 64, 256, 1000, 2000, 4000, 6000] {
        let tl = Treeline::new();
        let out = tl.on_a_full_disk(blocks * 512, &["status"]);
        failed += !out.status.success() as usize;
        assert_eq!(
            tl.number("SELECT count(*) FROM sys_transactions"),
            0,
            "{blocks}: {out:?}"
        );
        tl.tl(&["status"]);
    }
    assert!(failed > 5, "the limit did nothing");
}
