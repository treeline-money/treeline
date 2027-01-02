//! Two devices that start with the same data and change it separately.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;

use super::*;
use crate::config::ColumnMappings;
use crate::domain::{Account, BalanceSnapshot, Transaction};
use crate::services::import::{ImportOptions, ImportService};
use crate::services::{
    AccountFields, AccountService, BackupService, EncryptionService, SplitPart, TagChange,
    TransactionFields, TransactionService,
};

struct Device {
    dir: tempfile::TempDir,
    repo: Arc<DuckDbRepository>,
    key: Option<&'static str>,
    /// Whether this is what's in a backup
    restored: bool,
}

impl Device {
    fn new(key: Option<&'static str>) -> Self {
        let device = Self::of(None, key);
        device.repo.ensure_schema().unwrap();
        device
    }

    fn of(database: Option<&[u8]>, key: Option<&'static str>) -> Self {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("treeline.duckdb");
        if let Some(database) = database {
            std::fs::write(&path, database).unwrap();
        }
        let repo = Arc::new(DuckDbRepository::new(&path, key).unwrap());
        Self {
            dir,
            repo,
            key,
            restored: false,
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().join("treeline.duckdb")
    }

    fn copy(&self) -> Self {
        let copy = Self::of(Some(&std::fs::read(self.path()).unwrap()), self.key);
        Self {
            restored: self.restored,
            ..copy
        }
    }

    fn sql(&self, sql: &str) {
        self.repo.execute_sql(sql).unwrap();
    }

    fn rows(&self, sql: &str) -> Vec<String> {
        let result = self.repo.execute_query(sql).unwrap();
        let text = |v: &serde_json::Value| match v.as_str() {
            Some(text) => text.to_string(),
            None => v.to_string(),
        };
        let rows = result.rows.iter();
        rows.map(|row| row.iter().map(text).collect::<Vec<_>>().join(" "))
            .collect()
    }

    /// The account this bank account is, added if it isn't there yet
    fn bank_account(&self, bank_id: &str) -> String {
        let known = self.rows(&format!(
            "SELECT account_id FROM sys_accounts WHERE sf_id = '{bank_id}'"
        ));
        let mut account = Account::new(format!("Bank {bank_id}"));
        if let Some(id) = known.first() {
            account.id = id.clone();
        }
        account.sf_id = Some(bank_id.to_string());
        account.sf_name = Some(account.name.clone());
        account.sf_balance_date = Some(Utc::now().timestamp_micros());
        self.repo.upsert_account(&account).unwrap();
        account.id
    }

    /// What a bank sync does: update the account, add what's new, save the balance.
    fn sync(&self, bank_account: &str, transactions: &[(&str, i64, &str)]) {
        let account = self.bank_account(bank_account);
        let known = self.rows("SELECT sf_id FROM sys_transactions WHERE sf_id IS NOT NULL");
        let new: Vec<Transaction> = transactions
            .iter()
            .filter(|(id, ..)| !known.contains(&id.to_string()))
            .map(|(id, amount, description)| {
                let mut tx = Transaction::new(&account, (*amount).into(), day());
                tx.sf_id = Some(id.to_string());
                tx.sf_amount = Some(amount.to_string());
                tx.sf_description = Some(description.to_string());
                tx.description = Some(description.to_string());
                if description.contains("Bakery") {
                    tx.tags = vec!["food".to_string()];
                    tx.tags_auto_applied = true;
                }
                tx
            })
            .collect();
        self.repo.bulk_insert_transactions(&new).unwrap();
        let time = Utc::now().naive_utc();
        let balance = BalanceSnapshot::new(&account, 100.into(), time, "sync");
        self.repo.add_balance_snapshot(&balance).unwrap();
        self.sql(&format!(
            "INSERT INTO sys_integrations (integration_name, integration_settings, last_synced_at)
             VALUES ('simplefin', '{{}}', '{time}')
             ON CONFLICT DO UPDATE SET last_synced_at = excluded.last_synced_at"
        ));
        self.sql(&format!(
            "INSERT OR REPLACE INTO sys_holding_snapshots
                 (account_id, as_of, position_count, source, positions, created_at)
             VALUES ('{account}', '2026-05-04', 0, 'lunchflow', [], '{time}')"
        ));
    }

    fn id(&self, description: &str) -> String {
        let ids = self.rows(&format!(
            "SELECT transaction_id FROM sys_transactions
             WHERE description = '{description}' ORDER BY deleted_at NULLS FIRST LIMIT 1"
        ));
        ids.into_iter().next().unwrap()
    }

    fn transactions(&self) -> TransactionService {
        TransactionService::new(self.repo.clone())
    }

    fn tag(&self, description: &str, tags: &[&str]) {
        let change = TagChange {
            transaction_id: self.id(description),
            tags: tags.iter().map(|t| t.to_string()).collect(),
        };
        self.transactions().set_tags(&[change]).unwrap();
    }

    /// Import a file into the account.
    fn import(&self, account: &str, file: &str) {
        let path = self.dir.path().join("statement.csv");
        std::fs::write(&path, file).unwrap();
        let columns = ColumnMappings {
            date: "Date".into(),
            amount: "Amount".into(),
            description: Some("Description".into()),
            balance: Some("Balance".into()),
            ..Default::default()
        };
        ImportService::new(self.repo.clone(), self.dir.path().into())
            .import(&path, account, &columns, &ImportOptions::default(), false)
            .unwrap();
    }

    fn change(&self, description: &str, new: &str, amount: i64, day: u32) {
        let fields = TransactionFields {
            description: Some(new.to_string()),
            notes: None,
            amount: amount.into(),
            transaction_date: NaiveDate::from_ymd_opt(2026, 5, day).unwrap(),
            tags: Vec::new(),
        };
        let id = self.id(description);
        self.transactions().edit(&id, &fields).unwrap();
    }

    fn split(&self, description: &str, parts: &[(&str, i64)]) {
        let parts: Vec<SplitPart> = parts
            .iter()
            .map(|(description, amount)| SplitPart {
                description: Some(description.to_string()),
                amount: (*amount).into(),
            })
            .collect();
        let id = self.id(description);
        self.transactions().split(&id, &parts).unwrap();
    }

    /// What people see
    fn seen(&self) -> Vec<String> {
        self.rows(
            "SELECT description, amount::INTEGER, list_sort(coalesce(tags, []))::VARCHAR
             FROM transactions ORDER BY ALL",
        )
    }
}

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 5, 4).unwrap()
}

/// A comparison, and the copies it works with
struct Comparison {
    merge: Merge,
    key: Option<&'static str>,
    _copies: [Device; 2],
}

impl Comparison {
    fn conflicts(&self) -> usize {
        self.merge.report().summary.total_conflicts
    }

    fn finish(self, winner: Option<Side>) -> Result<Device> {
        let merged = self.merge.finish(winner)?;
        Ok(Device::of(Some(&merged), self.key))
    }
}

fn compare(base: &Device, local: &Device, hub: &Device) -> Comparison {
    let copies = [local.copy(), hub.copy()];
    let [local, hub] = &copies;
    let files = [&*base.path(), &local.path(), &hub.path()];
    let merge = Merge::new(files, base.key, local.restored).unwrap();
    Comparison {
        merge,
        key: base.key,
        _copies: copies,
    }
}

/// Merge without asking anything.
fn merged(base: &Device, local: &Device, hub: &Device) -> Device {
    let merge = compare(base, local, hub);
    assert_eq!(merge.conflicts(), 0, "{:#?}", questions(&merge));
    merge.finish(None).unwrap()
}

/// Merge with a question that has to come up, and this answer.
fn decided(base: &Device, local: &Device, hub: &Device, winner: Side) -> Device {
    let merge = compare(base, local, hub);
    assert!(merge.conflicts() > 0, "nothing was asked");
    merge.finish(Some(winner)).unwrap()
}

fn questions(comparison: &Comparison) -> Vec<String> {
    let mut questions = Vec::new();
    for table in &comparison.merge.report().tables {
        for change in &table.changes {
            let what = match change {
                Diff3RowChange::Modified { column_changes, .. } => {
                    let columns = column_changes.iter();
                    let columns = columns.filter(|c| c.origin == Origin::Conflict);
                    columns.map(|c| c.column.clone()).collect::<Vec<_>>()
                }
                Diff3RowChange::Added { origin, .. } if *origin == Origin::Conflict => {
                    vec!["added".to_string()]
                }
                Diff3RowChange::Removed { origin, .. } if *origin == Origin::Conflict => {
                    vec!["removed".to_string()]
                }
                _ => continue,
            };
            if !what.is_empty() {
                questions.push(format!("{}: {}", table.table.name, what.join(", ")));
            }
        }
    }
    questions
}

/// Both devices have a bank account with two transactions.
fn start() -> (Device, Device, Device) {
    start_with(None)
}

fn start_with(key: Option<&'static str>) -> (Device, Device, Device) {
    let base = Device::new(key);
    base.sync("ACT", &[("1", -20, "Bakery"), ("2", -50, "Shop")]);
    let (local, hub) = (base.copy(), base.copy());
    (base, local, hub)
}

const NEW: [(&str, i64, &str); 2] = [("3", -7, "Bakery 2"), ("4", -9, "Kiosk")];

#[test]
fn both_syncing_with_the_bank_is_no_question_and_no_duplicate() {
    let (base, local, hub) = start();
    local.sync("ACT", &NEW);
    hub.sync("ACT", &NEW[..1]);
    let result = merged(&base, &local, &hub);
    assert_eq!(
        result.seen(),
        [
            "Bakery -20 [food]",
            "Bakery 2 -7 [food]",
            "Kiosk -9 []",
            "Shop -50 []"
        ]
    );
    // Everybody else already knows the hub's id.
    assert_eq!(result.id("Bakery 2"), hub.id("Bakery 2"));
    assert_eq!(result.id("Kiosk"), local.id("Kiosk"));
    // Both balances are from the bank, so both stay.
    let balances = "SELECT count(*) FROM sys_balance_snapshots";
    assert_eq!(result.rows(balances), ["3"]);
}

#[test]
fn what_both_did_with_a_new_transaction_comes_together() {
    let (base, local, hub) = start();
    for device in [&local, &hub] {
        device.sync("ACT", &NEW);
    }
    local.sql("UPDATE sys_transactions SET notes = 'cash' WHERE description = 'Kiosk'");
    hub.tag("Kiosk", &["it's fun", "a, b"]);
    local.tag("Bakery 2", &["food", "breakfast"]);
    let result = merged(&base, &local, &hub);
    assert_eq!(result.seen().len(), 4);
    let kiosk = "SELECT notes, tags[1], tags[2] FROM transactions WHERE description = 'Kiosk'";
    assert_eq!(result.rows(kiosk), ["cash it's fun a, b"]);
    assert!(result
        .seen()
        .contains(&"Bakery 2 -7 [breakfast, food]".to_string()));
}

#[test]
fn a_new_transaction_tagged_differently_is_a_question() {
    let (base, local, hub) = start();
    for (device, tag) in [(&local, "mine"), (&hub, "theirs")] {
        device.sync("ACT", &NEW);
        device.tag("Kiosk", &[tag]);
    }
    assert_eq!(
        questions(&compare(&base, &local, &hub)),
        ["sys_transactions: tags"]
    );
    for (winner, expected) in [(Side::A, "Kiosk -9 [mine]"), (Side::B, "Kiosk -9 [theirs]")] {
        let result = decided(&base, &local, &hub, winner);
        assert_eq!(result.seen().len(), 4);
        assert!(result.seen().contains(&expected.to_string()));
    }
}

#[test]
fn an_account_both_found_at_the_bank_is_there_once() {
    let (base, local, hub) = start();
    for device in [&local, &hub] {
        device.sync("NEW", &NEW);
    }
    local.sql("UPDATE sys_accounts SET nickname = 'Holidays' WHERE sf_id = 'NEW'");
    // Plugins save account ids too.
    let old_id = local.bank_account("NEW");
    local.sql("CREATE SCHEMA plugin_x");
    local.sql("CREATE TABLE plugin_x.goals (goal_id VARCHAR PRIMARY KEY, account_id VARCHAR)");
    local.sql(&format!(
        "INSERT INTO plugin_x.goals VALUES ('g', '{old_id}')"
    ));

    let result = merged(&base, &local, &hub);
    let accounts = "SELECT sf_id, nickname FROM sys_accounts ORDER BY sf_id";
    assert_eq!(result.rows(accounts), ["ACT null", "NEW Holidays"]);
    assert_eq!(result.seen().len(), 4);
    let goal = "SELECT nickname FROM plugin_x.goals JOIN sys_accounts USING (account_id)";
    assert_eq!(result.rows(goal), ["Holidays"]);
}

#[test]
fn different_changes_to_one_transaction_are_no_question() {
    let (base, local, hub) = start();
    local.tag("Shop", &["home"]);
    hub.sql("UPDATE sys_transactions SET notes = 'sofa', updated_at = now()::TIMESTAMP WHERE description = 'Shop'");
    let result = merged(&base, &local, &hub);
    let shop = "SELECT notes, tags::VARCHAR FROM transactions WHERE description = 'Shop'";
    assert_eq!(result.rows(shop), ["sofa [home]"]);
}

const STATEMENT: &str = "Date,Description,Amount,Balance
2026-05-01,Coffee,-3.50,96.50
2026-05-01,Coffee,-3.50,93.00
2026-05-02,Rent,-50.00,43.00
2026-05-03,Gym,-9.00,34.00
";

/// Both have an account whose bank only offers files.
fn start_with_files() -> (String, [Device; 3]) {
    let base = Device::new(None);
    let service = AccountService::new(base.repo.clone());
    let account = service
        .create(AccountFields::new("Paper", None), "USD", None)
        .unwrap();
    let (local, hub) = (base.copy(), base.copy());
    (account, [base, local, hub])
}

#[test]
fn the_same_file_on_both_is_there_once() {
    let (account, [base, local, hub]) = start_with_files();
    local.import(&account, STATEMENT);
    hub.import(&account, STATEMENT);
    let result = merged(&base, &local, &hub);
    assert_eq!(
        result.seen(),
        ["Coffee -4 []", "Coffee -4 []", "Gym -9 []", "Rent -50 []"]
    );
    let balances = "SELECT snapshot_time::DATE, balance FROM sys_balance_snapshots ORDER BY 1";
    assert_eq!(result.rows(balances), hub.rows(balances));

    // Another file on one of them, with some of the same
    local.import(
        &account,
        &format!("{STATEMENT}2026-05-04,Zoo,-1.00,33.00\n"),
    );
    assert_eq!(merged(&base, &local, &hub).seen().len(), 5);
    assert_eq!(merged(&base, &hub, &local).seen().len(), 5);
}

#[test]
fn what_both_did_with_an_imported_transaction_comes_together() {
    let (account, [base, local, hub]) = start_with_files();
    local.import(&account, STATEMENT);
    hub.import(&account, STATEMENT);
    local.tag("Rent", &["home"]);
    local.change("Gym", "Climbing", -9, 3);
    hub.change("Gym", "Gym", -12, 4);
    // One of the two coffees on each. It has to be the same one, or both are gone.
    for device in [&local, &hub] {
        let id = device.id("Coffee");
        device.transactions().delete(&[id]).unwrap();
    }
    let expected = ["Climbing -12 []", "Coffee -4 []", "Rent -50 [home]"];
    assert_eq!(merged(&base, &local, &hub).seen(), expected);
    assert_eq!(merged(&base, &hub, &local).seen(), expected);

    let days = "SELECT transaction_date::VARCHAR FROM transactions WHERE amount = -12";
    assert_eq!(merged(&base, &local, &hub).rows(days), ["2026-05-04"]);

    // Changed so much on both that nobody can tell what it was: both stay.
    let (before, there) = (local.copy(), hub.copy());
    before.change("Climbing", "Climbing", -11, 3);
    assert_eq!(merged(&base, &before, &there).seen().len(), 4);

    // Differently on each is a question.
    hub.tag("Rent", &["bills"]);
    let result = decided(&base, &local, &hub, Side::A);
    assert_eq!(result.seen(), expected);
    let result = decided(&base, &local, &hub, Side::B);
    assert_eq!(result.seen()[2], "Rent -50 [bills]");
}

#[test]
fn what_both_have_already_isnt_mixed_up_with_what_one_imported() {
    let (account, [base, local, hub]) = start_with_files();
    local.import(
        &account,
        "Date,Description,Amount,Balance\n2026-05-01,Coffee,-3.50,96.50\n",
    );
    let fingerprint = local.rows("SELECT csv_fingerprint FROM sys_transactions");
    // The same id on both, one that's always the last in line
    for device in [&local, &hub] {
        device.sql(&format!(
            "INSERT INTO sys_transactions (transaction_id, account_id, amount, description,
                 transaction_date, posted_date, csv_fingerprint, csv_batch_id)
             VALUES ('zzz', '{account}', -3.5, 'Coffee', '2026-05-01', '2026-05-01', '{}', 'b')",
            fingerprint[0]
        ));
    }
    let ids = "SELECT transaction_id FROM sys_transactions ORDER BY 1";
    assert_eq!(merged(&base, &local, &hub).rows(ids), local.rows(ids));
    assert_eq!(merged(&base, &hub, &local).rows(ids), local.rows(ids));
}

#[test]
fn deleting_on_both_is_no_question() {
    let (base, local, hub) = start();
    for device in [&local, &hub] {
        let id = device.id("Shop");
        device.transactions().delete(&[id]).unwrap();
    }
    assert_eq!(merged(&base, &local, &hub).seen(), ["Bakery -20 [food]"]);
}

#[test]
fn splitting_on_both_keeps_one_of_the_splits() {
    let (base, local, hub) = start();
    local.split("Shop", &[("a1", -10), ("a2", -40)]);
    hub.split("Shop", &[("b1", -25), ("b2", -25)]);
    let mine = decided(&base, &local, &hub, Side::A);
    assert_eq!(mine.seen(), ["Bakery -20 [food]", "a1 -10 []", "a2 -40 []"]);
    let theirs = decided(&base, &local, &hub, Side::B);
    assert_eq!(
        theirs.seen(),
        ["Bakery -20 [food]", "b1 -25 []", "b2 -25 []"]
    );
}

/// The last common version doesn't have the transaction: a sync was cut off before it
/// could save that.
#[test]
fn a_new_transaction_both_have_already_is_whole_or_split() {
    let (base, whole, _) = start();
    whole.sync("ACT", &NEW);
    let (split, other) = (whole.copy(), whole.copy());
    split.split("Kiosk", &[("a1", -4), ("a2", -5)]);
    other.split("Kiosk", &[("b1", -3), ("b2", -6)]);
    let undone = split.copy();
    undone.transactions().unsplit(&whole.id("Kiosk")).unwrap();
    for (one, two) in [(&split, &whole), (&split, &other), (&split, &undone)] {
        for (local, hub) in [(one, two), (two, one)] {
            let mine = decided(&base, local, hub, Side::A);
            assert_eq!(mine.seen(), local.seen());
            let theirs = decided(&base, local, hub, Side::B);
            assert_eq!(theirs.seen(), hub.seen());
        }
    }
}

/// The hub got the split, but its answer was lost. Then somebody undid it.
#[test]
fn a_split_the_hub_already_got_can_be_undone() {
    let (base, _, _) = start();
    let split = base.copy();
    split.split("Shop", &[("a1", -10), ("a2", -40)]);
    let undone = split.copy();
    undone.transactions().unsplit(&base.id("Shop")).unwrap();
    for (local, hub) in [(&undone, &split), (&split, &undone)] {
        let mine = decided(&base, local, hub, Side::A);
        assert_eq!(mine.seen(), local.seen());
        let theirs = decided(&base, local, hub, Side::B);
        assert_eq!(theirs.seen(), hub.seen());
    }
}

/// If there's a mistake in how a decision is carried out, nothing is saved.
#[test]
fn something_else_than_what_was_decided_isnt_saved() {
    let (base, local, hub) = start();
    local.transactions().delete(&[local.id("Shop")]).unwrap();
    let mut merge = compare(&base, &local, &hub);
    let tables = merge.merge.report.tables.iter_mut();
    for table in tables.filter(|t| t.table.name == "sys_transactions") {
        table.changes.clear();
    }
    let error = merge.finish(None).err().unwrap();
    assert!(error.to_string().contains("than what was decided"));
    assert!(fails_every_time(&error));
}

#[test]
fn a_full_disk_doesnt_fail_every_time() {
    let full = std::io::Error::other("no space");
    let full = anyhow::Error::from(full).context("Failed to merge");
    assert!(!fails_every_time(&full));
    let error = |text: &str| fails_every_time(&anyhow::anyhow!("Failed to merge: {text}"));
    assert!(!error("IO Error: Could not write file"));
    assert!(!error("FATAL Error: Failed to create checkpoint"));
    assert!(!error("Something nobody knows"));
    assert!(error("Constraint Error: Duplicate key"));
}

/// Both have it, and only disagree about a part that isn't there anymore.
#[test]
fn what_both_have_already_stays_whoever_wins() {
    let (base, whole, _) = start();
    whole.sync("ACT", &NEW);
    let kiosk = whole.id("Kiosk");
    whole.split("Kiosk", &[("a1", -4), ("a2", -5)]);
    let undone = |tag: &str| {
        let device = whole.copy();
        device.tag("a1", &[tag]);
        device.transactions().unsplit(&kiosk).unwrap();
        device
    };
    let (local, hub) = (undone("food"), undone("work"));
    let ids = "SELECT transaction_id FROM sys_transactions ORDER BY 1";
    for winner in [Side::A, Side::B] {
        let result = decided(&base, &local, &hub, winner);
        assert_eq!(result.seen(), local.seen());
        assert_eq!(result.rows(ids), local.rows(ids));
    }
}

#[test]
fn whether_a_changed_rule_stays_is_up_to_you() {
    let (base, _, _) = start();
    let name = "SELECT name FROM sys_transactions_rules";
    base.sql(
        "INSERT INTO sys_transactions_rules (rule_id, name, sql_condition, tags)
         VALUES ('r', 'Food', 'true', ['food'])",
    );
    let (without, changed) = (base.copy(), base.copy());
    without.sql("DELETE FROM sys_transactions_rules");
    changed.sql("UPDATE sys_transactions_rules SET name = 'Meals'");
    let result = |local, hub, winner| decided(&base, local, hub, winner).rows(name);
    assert_eq!(result(&without, &changed, Side::A), [""; 0]);
    assert_eq!(result(&without, &changed, Side::B), ["Meals"]);
    assert_eq!(result(&changed, &without, Side::A), ["Meals"]);
    assert_eq!(result(&changed, &without, Side::B), [""; 0]);
}

#[test]
fn a_split_stays_whole_if_only_one_part_was_changed() {
    let (before, _, _) = start();
    let base = before.copy();
    base.split("Shop", &[("a1", -10), ("a2", -40)]);
    let tagged = base.copy();
    tagged.tag("a1", &["food"]);
    let unsplit = base.copy();
    let parent = "SELECT DISTINCT parent_transaction_id FROM sys_transactions
                  WHERE parent_transaction_id IS NOT NULL";
    let parent = unsplit.rows(parent).remove(0);
    unsplit.transactions().unsplit(&parent).unwrap();
    // A backup from before the split doesn't have the parts at all.
    let restored = Device {
        restored: true,
        ..before.copy()
    };
    let whole = ["Bakery -20 [food]", "Shop -50 []"];
    let parts = ["Bakery -20 [food]", "a1 -10 [food]", "a2 -40 []"];
    for without in [&unsplit, &restored] {
        let result = |local, hub, winner| decided(&base, local, hub, winner).seen();
        assert_eq!(result(without, &tagged, Side::A), whole);
        assert_eq!(result(without, &tagged, Side::B), parts);
        assert_eq!(result(&tagged, without, Side::A), parts);
        assert_eq!(result(&tagged, without, Side::B), whole);
    }
}

#[test]
fn tags_in_another_order_are_the_same_tags() {
    let (before, _, _) = start();
    before.tag("Shop", &["trip", "home"]);
    // One side only has them in another order. The other did something with it.
    let turned = before.copy();
    turned.tag("Shop", &["home", "trip"]);
    let split = before.copy();
    split.split("Shop", &[("a1", -10), ("a2", -40)]);
    let tagged = before.copy();
    tagged.tag("Shop", &["home", "trip", "work"]);
    for other in [&split, &tagged, &turned] {
        for (local, hub) in [(&turned, other), (other, &turned)] {
            assert_eq!(merged(&before, local, hub).seen(), other.seen());
        }
    }
    // Only the last common copy has another order.
    for (local, hub) in [(&tagged, &before), (&before, &tagged)] {
        assert_eq!(merged(&turned, local, hub).seen(), tagged.seen());
    }
    // Both added the same.
    let too = before.copy();
    too.tag("Shop", &["work", "home", "trip"]);
    assert_eq!(merged(&before, &too, &tagged).seen(), tagged.seen());
}

#[test]
fn undoing_a_split_on_both_is_no_question_after_restoring_a_backup() {
    let (before, _, _) = start();
    let split = before.copy();
    split.split("Shop", &[("a1", -10), ("a2", -40)]);
    let parent = "SELECT DISTINCT parent_transaction_id FROM sys_transactions
                  WHERE parent_transaction_id IS NOT NULL";
    let parent = split.rows(parent).remove(0);
    let (base, other) = (split.copy(), split.copy());
    for device in [&base, &other] {
        device.transactions().unsplit(&parent).unwrap();
    }
    // The other one undid it later, so the hub has that moment now.
    let hub = merged(&split, &base, &other);
    let restored = Device {
        restored: true,
        ..before.copy()
    };
    let whole = ["Bakery -20 [food]", "Shop -50 []"];
    assert_eq!(merged(&base, &restored, &hub).seen(), whole);
}

#[test]
fn deleting_or_splitting_what_the_other_changed_is_a_question() {
    for split in [true, false] {
        let (base, local, hub) = start();
        if split {
            local.split("Shop", &[("a1", -10), ("a2", -40)]);
        } else {
            let id = local.id("Shop");
            local.transactions().delete(&[id]).unwrap();
        }
        hub.tag("Shop", &["home"]);
        let mine = decided(&base, &local, &hub, Side::A);
        assert_eq!(mine.seen(), local.seen());
        let theirs = decided(&base, &local, &hub, Side::B);
        assert_eq!(theirs.seen(), ["Bakery -20 [food]", "Shop -50 [home]"]);
    }
}

#[test]
fn a_removed_account_takes_what_the_bank_added_with_it() {
    let (base, local, hub) = start();
    let account = local.bank_account("ACT");
    local.repo.delete_account(&account).unwrap();
    hub.sync("ACT", &NEW);
    let result = merged(&base, &local, &hub);
    assert!(result.seen().is_empty());
    assert!(result.rows("SELECT 1 FROM sys_accounts").is_empty());
}

#[test]
fn removing_an_account_the_other_still_uses_is_a_question() {
    let (base, local, hub) = start();
    let account = local.bank_account("ACT");
    local.repo.delete_account(&account).unwrap();
    let fields = TransactionFields {
        description: Some("By hand".to_string()),
        notes: None,
        amount: Decimal::from(-3),
        transaction_date: day(),
        tags: vec![],
    };
    hub.transactions().add(&account, fields).unwrap();
    assert_eq!(
        questions(&compare(&base, &local, &hub)),
        ["sys_accounts: removed"]
    );
    let removed = decided(&base, &local, &hub, Side::A);
    assert!(removed.rows("SELECT 1 FROM sys_accounts").is_empty());
    // The account is back with everything that was in it.
    let kept = decided(&base, &local, &hub, Side::B);
    assert_eq!(kept.seen(), hub.seen());
    let balances = "SELECT count(*) FROM sys_balance_snapshots";
    assert_eq!(kept.rows(balances), hub.rows(balances));
}

#[test]
fn a_tag_in_an_account_the_other_removed_is_a_question() {
    let (base, local, hub) = start();
    let account = local.bank_account("ACT");
    local.repo.delete_account(&account).unwrap();
    hub.sync("ACT", &NEW);
    hub.tag("Kiosk", &["snack"]);
    assert!(decided(&base, &local, &hub, Side::A).seen().is_empty());
    let kept = decided(&base, &local, &hub, Side::B);
    assert_eq!(kept.seen(), hub.seen());
}

#[test]
fn an_account_renamed_on_both_is_a_question_but_its_balance_isnt() {
    let (base, local, hub) = start();
    let account = base.bank_account("ACT");
    let service = |device: &Device| AccountService::new(device.repo.clone());
    for (device, name) in [(&local, "Mine"), (&hub, "Theirs")] {
        device.sync("ACT", &NEW);
        service(device)
            .edit(&account, AccountFields::new(name, None))
            .unwrap();
    }
    assert_eq!(
        questions(&compare(&base, &local, &hub)),
        ["sys_accounts: name"]
    );
}

/// The first version of a plugin
const GOALS: &str = "CREATE SCHEMA plugin_goals;
    CREATE TABLE plugin_goals.schema_migrations (version INTEGER PRIMARY KEY, name VARCHAR, executed_at TIMESTAMP);
    INSERT INTO plugin_goals.schema_migrations VALUES (1, 'first', '2026-01-01');
    CREATE TABLE plugin_goals.goals (id VARCHAR PRIMARY KEY, name VARCHAR, target DECIMAL(15,2));
    CREATE VIEW plugin_goals.doctor AS SELECT count(*) AS goals FROM plugin_goals.goals;
    INSERT INTO plugin_goals.goals VALUES ('house', 'House', 100), ('bike', 'Bike', 200)";

/// The second, which the app sets up when it starts
const GOALS_2: &str = "INSERT INTO plugin_goals.schema_migrations VALUES (2, 'second', now()::TIMESTAMP);
    ALTER TABLE plugin_goals.goals ADD COLUMN currency VARCHAR;
    ALTER TABLE plugin_goals.goals ADD COLUMN done BOOLEAN DEFAULT false;
    CREATE TABLE plugin_goals.icons (id VARCHAR PRIMARY KEY, icon VARCHAR DEFAULT 'star', tags VARCHAR[] DEFAULT []);
    CREATE INDEX icons_by_icon ON plugin_goals.icons(icon);
    CREATE OR REPLACE VIEW plugin_goals.a_needs_z AS SELECT * FROM plugin_goals.goals;
    CREATE OR REPLACE VIEW plugin_goals.zz AS SELECT currency FROM plugin_goals.goals;
    CREATE OR REPLACE VIEW plugin_goals.a_needs_z AS SELECT count(*) AS n FROM plugin_goals.zz;
    CREATE MACRO plugin_goals.of(c) AS TABLE SELECT id FROM plugin_goals.goals WHERE currency = c ORDER BY id;
    CREATE OR REPLACE VIEW plugin_goals.doctor AS SELECT count(currency) AS goals FROM plugin_goals.goals";

/// A plugin (or Treeline) was updated on one side only. That can't be a reason not to
/// sync, and what the update set up has to be there afterwards: it isn't done again.
#[test]
fn a_plugin_updated_on_one_side_works_on_both() {
    for (key, hub_is_updated) in [(None, true), (None, false), (Some("6b6579"), false)] {
        let first = Device::new(key);
        first.sql(GOALS);
        let (base, updated, other) = (first.copy(), first.copy(), first.copy());
        updated.sql(GOALS_2);
        updated.sql(
            "UPDATE plugin_goals.goals SET currency = 'BRL', done = true WHERE id = 'house';
             INSERT INTO plugin_goals.goals VALUES ('rio', 'Rio', 300, 'BRL', false);
             INSERT INTO plugin_goals.icons (id) VALUES ('rio')",
        );
        other.sql(
            "UPDATE plugin_goals.goals SET target = 250 WHERE id = 'bike';
             INSERT INTO plugin_goals.goals VALUES ('car', 'Car', 400)",
        );
        let merged = match hub_is_updated {
            true => merged(&base, &other, &updated),
            false => merged(&base, &updated, &other),
        };
        let says = |sql: &str, expected: &[&str]| assert_eq!(merged.rows(sql), expected, "{sql}");
        says(
            "SELECT id, target::INTEGER, currency, done FROM plugin_goals.goals ORDER BY id",
            &[
                "bike 250 null false",
                "car 400 null false",
                "house 100 BRL true",
                "rio 300 BRL false",
            ],
        );
        says(
            "SELECT max(version) FROM plugin_goals.schema_migrations",
            &["2"],
        );
        says("SELECT * FROM plugin_goals.doctor", &["2"]);
        says("SELECT * FROM plugin_goals.a_needs_z", &["4"]);
        says("SELECT * FROM plugin_goals.of('BRL')", &["house", "rio"]);
        says(
            "SELECT count(*) FROM duckdb_indexes() WHERE index_name = 'icons_by_icon'",
            &["1"],
        );
        // What the plugin does next also counts on what it set up.
        merged.sql(
            "INSERT INTO plugin_goals.icons (id) VALUES ('car');
             INSERT INTO plugin_goals.goals (id) VALUES ('new');
             INSERT INTO plugin_goals.icons (id) VALUES ('car') ON CONFLICT (id) DO NOTHING",
        );
        says(
            "SELECT id, icon, len(tags) FROM plugin_goals.icons ORDER BY id",
            &["car star 0", "rio star 0"],
        );
        says(
            "SELECT done FROM plugin_goals.goals WHERE id = 'new'",
            &["false"],
        );
    }
}

#[test]
fn a_plugin_updated_on_both_sides_is_no_question() {
    let first = Device::new(None);
    first.sql(GOALS);
    let (base, local, hub) = (first.copy(), first.copy(), first.copy());
    for (device, name) in [(&local, "Rio"), (&hub, "Car")] {
        device.sql(GOALS_2);
        device.sql(&format!(
            "INSERT INTO plugin_goals.goals VALUES ('{name}', '{name}', 300, 'BRL', false)"
        ));
    }
    let merged = merged(&base, &local, &hub);
    assert_eq!(merged.rows("SELECT * FROM plugin_goals.doctor"), ["2"]);
    assert_eq!(
        merged.rows("SELECT * FROM plugin_goals.of('BRL')"),
        ["Car", "Rio"]
    );
}

/// What only one side has, and what one side removed
#[test]
fn views_and_tables_somebody_made_or_removed() {
    let first = Device::new(None);
    first.sql("CREATE TABLE old (id INTEGER); CREATE VIEW mine AS SELECT 1 AS n");
    let (base, local, hub) = (first.copy(), first.copy(), first.copy());
    local.sql("CREATE OR REPLACE VIEW mine AS SELECT 2 AS n; DROP TABLE old; CREATE TABLE a (n INTEGER); INSERT INTO a VALUES (7)");
    hub.sql(
        "CREATE VIEW theirs AS SELECT 3 AS n; CREATE TABLE b (n INTEGER); INSERT INTO b VALUES (8)",
    );
    let merged = merged(&base, &local, &hub);
    let all = "SELECT mine.n, theirs.n, a.n, b.n FROM mine, theirs, a, b";
    assert_eq!(merged.rows(all), ["2 3 7 8"]);
    let old = "SELECT count(*) FROM duckdb_tables() WHERE table_name = 'old'";
    assert_eq!(merged.rows(old), ["0"]);
}

#[test]
fn a_currency_thats_changed_on_one_side_goes_to_the_other() {
    let base = start().0;
    let service = |device: &Device| AccountService::new(device.repo.clone());
    let cash = service(&base)
        .create(AccountFields::new("Cash", None), "USD", None)
        .unwrap();
    let change = |device: &Device, name: &str, currency: &str| {
        let fields = AccountFields {
            currency: Some(currency.into()),
            ..AccountFields::new(name, None)
        };
        service(device).edit(&cash, fields).unwrap();
    };
    let (local, hub) = (base.copy(), base.copy());
    change(&local, "Cash", "BRL");
    hub.sync("ACT", &NEW);
    let currency = "SELECT currency FROM sys_accounts WHERE name = 'Cash'";
    assert_eq!(merged(&base, &local, &hub).rows(currency), ["BRL"]);
    assert_eq!(merged(&base, &hub, &local).rows(currency), ["BRL"]);

    change(&hub, "Cash", "BRL");
    assert_eq!(merged(&base, &local, &hub).rows(currency), ["BRL"]);
    change(&hub, "Cash", "EUR");
    assert_eq!(
        questions(&compare(&base, &local, &hub)),
        ["sys_accounts: currency"]
    );
    let kept = decided(&base, &local, &hub, Side::B);
    assert_eq!(kept.rows(currency), ["EUR"]);
}

#[test]
fn a_duplicate_from_before_stays_as_it_is() {
    let (base, local, hub) = start();
    let twice = "INSERT INTO sys_transactions
                 SELECT * REPLACE ('copy' AS transaction_id) FROM sys_transactions WHERE sf_id = '2'";
    for device in [&base, &local, &hub] {
        device.sql(twice);
    }
    local.sync("ACT", &NEW);
    hub.sync("ACT", &NEW);
    let result = merged(&base, &local, &hub);
    let count = "SELECT count(*) FROM sys_transactions";
    assert_eq!(result.rows(count), ["5"]);
}

#[test]
fn restoring_a_backup_loses_nothing_the_bank_sent() {
    let old = start().0;
    let base = old.copy();
    base.sync("ACT", &NEW);
    base.split("Kiosk", &[("Half", -4), ("Rest", -5)]);
    base.tag("Bakery 2", &["snack"]);
    let hub = base.copy();
    let mut local = old.copy();
    local.restored = true;
    assert_eq!(merged(&base, &local, &hub).seen(), base.seen());
    // Or the bank sent the last few again, with new ids. On either side.
    local.sync("ACT", &NEW);
    assert_eq!(merged(&base, &local, &hub).seen(), base.seen());
    local.restored = false;
    assert_eq!(merged(&base, &hub, &local).seen(), base.seen());
}

/// The backup has a transaction under the id it had before both came together.
#[test]
fn restoring_a_split_that_was_undone_is_no_question() {
    let (before, local, hub) = start();
    for device in [&local, &hub] {
        device.sync("ACT", &NEW);
    }
    local.split("Kiosk", &[("Half", -4), ("Rest", -5)]);
    let restored = Device {
        restored: true,
        ..local.copy()
    };
    let base = merged(&before, &local, &hub);
    let parent = "SELECT DISTINCT parent_transaction_id FROM sys_transactions
                  WHERE parent_transaction_id IS NOT NULL";
    base.transactions()
        .unsplit(&base.rows(parent).remove(0))
        .unwrap();
    assert_ne!(base.id("Kiosk"), restored.rows(parent)[0]);

    let hub = base.copy();
    // Whoever restores a backup wants what was in it.
    assert_eq!(merged(&base, &restored, &hub).seen(), restored.seen());
}

/// Both have an account that the last common version doesn't: a sync was cut off before
/// it could save that.
#[test]
fn a_new_account_both_have_already_is_no_question() {
    let (base, local, _) = start();
    local.sync("NEW", &NEW);
    local.sql(
        "INSERT INTO sys_accounts (account_id, name, currency, created_at, updated_at)
               VALUES ('cash', 'Cash', 'USD', '2026-05-04', '2026-05-04')",
    );
    let hub = local.copy();
    let more = [NEW[0], NEW[1], ("5", -3, "Kiosk 2")];
    for device in [&local, &hub] {
        device.sync("NEW", &more);
    }
    local.sql("UPDATE sys_accounts SET nickname = 'Holidays' WHERE sf_id = 'NEW'");
    hub.sql("UPDATE sys_accounts SET name = 'Our holidays' WHERE sf_id = 'NEW'");
    let result = merged(&base, &local, &hub);
    let accounts = "SELECT name, nickname FROM sys_accounts ORDER BY 1";
    let all = ["Bank ACT null", "Cash null", "Our holidays Holidays"];
    assert_eq!(result.rows(accounts), all);
    assert_eq!(result.seen().len(), 5);

    // Nobody can tell anymore what this one was called.
    hub.sql("UPDATE sys_accounts SET name = 'Wallet' WHERE account_id = 'cash'");
    let name = "SELECT name FROM sys_accounts WHERE account_id = 'cash'";
    for (winner, expected) in [(Side::A, "Cash"), (Side::B, "Wallet")] {
        let result = decided(&base, &local, &hub, winner);
        assert_eq!(result.rows(name), [expected]);
        assert_eq!(result.seen().len(), 5);
    }
}

#[test]
fn a_new_transaction_moved_to_a_new_account_stays_there() {
    for moved_on_hub in [false, true] {
        let (base, local, hub) = start();
        for device in [&local, &hub] {
            device.sync("ACT", &NEW);
        }
        let one = if moved_on_hub { &hub } else { &local };
        one.sql(
            "INSERT INTO sys_accounts (account_id, name, currency, created_at, updated_at)
                 VALUES ('cash', 'Cash', 'USD', '2026-05-04', '2026-05-04')",
        );
        one.sql("UPDATE sys_transactions SET account_id = 'cash' WHERE description = 'Kiosk'");
        let result = merged(&base, &local, &hub);
        let moved = "SELECT description FROM sys_transactions WHERE account_id = 'cash'";
        assert_eq!(result.rows(moved), ["Kiosk"]);
        assert_eq!(result.seen().len(), 4);
    }
}

#[test]
fn restoring_a_backup_from_before_an_account_keeps_the_account() {
    let base = start().0;
    let mut local = base.copy();
    local.restored = true;
    let by_hand = |device: &Device, name: &str| {
        let fields = AccountFields::new(name, None);
        let service = AccountService::new(device.repo.clone());
        service.create(fields, "USD", None).unwrap()
    };
    base.sync("NEW", &NEW);
    by_hand(&base, "Cash");
    let hub = base.copy();
    let result = merged(&base, &local, &hub);
    // What people did since the backup is taken back.
    let names = "SELECT name FROM sys_accounts ORDER BY 1";
    assert_eq!(result.rows(names), ["Bank ACT", "Bank NEW"]);
    assert_eq!(result.seen(), hub.seen());
    for table in ["sys_balance_snapshots", "sys_holding_snapshots"] {
        let count = format!("SELECT count(*) FROM {table}");
        assert_eq!(result.rows(&count), hub.rows(&count));
    }
}

#[test]
fn a_transaction_deleted_with_sql_stays_deleted() {
    let (base, local, hub) = start();
    local.sql("DELETE FROM sys_transactions WHERE sf_id = '2'");
    hub.sync("ACT", &NEW);
    let result = merged(&base, &local, &hub).seen().join(", ");
    assert_eq!(result, "Bakery -20 [food], Bakery 2 -7 [food], Kiosk -9 []");
}

#[test]
fn settings_of_different_bank_accounts_are_no_question() {
    let (base, local, hub) = start();
    let set = |device: &Device, settings: &str| {
        device.sql(&format!(
            "UPDATE sys_integrations SET integration_settings = '{settings}'"
        ))
    };
    let saved = "SELECT integration_settings::VARCHAR FROM sys_integrations";
    let skip =
        |account| format!(r#"{{"accountSettings":{{"{account}":{{"disabled":true}}}},"k":1}}"#);
    for device in [&base, &local, &hub] {
        set(device, r#"{"k":1}"#);
    }
    set(&local, &skip("A"));
    set(&hub, &skip("B"));
    assert_eq!(
        merged(&base, &local, &hub).rows(saved),
        [r#"{"accountSettings":{"A":{"disabled":true},"B":{"disabled":true}},"k":1}"#]
    );
    set(
        &hub,
        r#"{"accountSettings":{"A":{"balancesOnly":true,"disabled":true}},"k":1}"#,
    );
    merged(&base, &local, &hub);
    // Both changed the key
    set(&local, r#"{"k":2}"#);
    set(&hub, r#"{"k":3}"#);
    assert_eq!(
        questions(&compare(&base, &local, &hub)),
        ["sys_integrations: integration_settings"]
    );
}

#[test]
fn a_backup_from_before_the_first_setting_is_no_question() {
    let (base, local, hub) = start();
    let set = |device: &Device, settings: &str| {
        device.sql(&format!(
            "UPDATE sys_integrations SET integration_settings = '{settings}'"
        ));
    };
    set(
        &base,
        r#"{"accountSettings":{"A":{"disabled":false}},"k":1}"#,
    );
    set(&local, r#"{"k":1}"#);
    let of_hub = r#"{"accountSettings":{"A":{"disabled":false},"B":{"disabled":true}},"k":1}"#;
    set(&hub, of_hub);

    assert_eq!(compare(&base, &local, &hub).conflicts(), 0);
    let saved = "SELECT integration_settings::VARCHAR FROM sys_integrations
                 WHERE integration_settings->'accountSettings'->'B'->>'disabled' = 'true'";
    assert_eq!(merged(&base, &local, &hub).rows(saved).len(), 1);
}

/// The first start of a newer version does that, and not on all of them at the same time.
#[test]
fn accounts_that_got_the_currency_from_settings_are_no_question() {
    let base = Device::new(None);
    base.sql("INSERT INTO sys_accounts (account_id, name) VALUES ('giro', 'Giro')");
    for (here, on_hub) in [(true, false), (false, true), (true, true)] {
        let (local, hub) = (base.copy(), base.copy());
        for (device, updated) in [(&local, here), (&hub, on_hub)] {
            if updated {
                device.repo.ensure_schema_with("EUR").unwrap();
            }
        }
        hub.sql("UPDATE sys_accounts SET name = 'Girokonto'");
        assert_eq!(compare(&base, &local, &hub).conflicts(), 0);
        let result = merged(&base, &local, &hub);
        // And it isn't done again in what comes out.
        result.repo.ensure_schema_with("BRL").unwrap();
        let accounts = result.rows("SELECT name, currency FROM sys_accounts");
        assert_eq!(accounts, ["Girokonto EUR"]);
    }
}

#[test]
fn an_account_removed_and_found_again_is_there_once() {
    let base = start().0;
    base.tag("Shop", &["home"]);
    for removed_on_hub in [false, true] {
        let (local, hub) = (base.copy(), base.copy());
        let (one, other) = match removed_on_hub {
            true => (&hub, &local),
            false => (&local, &hub),
        };
        one.repo.delete_account(&one.bank_account("ACT")).unwrap();
        other.tag("Bakery", &["food", "bread"]);
        // The bank is there, but doesn't send any transactions yet.
        one.sync("ACT", &[]);
        assert_eq!(merged(&base, &local, &hub).seen(), other.seen());
        one.sync("ACT", &[("1", -20, "Bakery"), ("2", -50, "Shop")]);
        let result = merged(&base, &local, &hub);
        for table in ["sys_accounts", "sys_holding_snapshots"] {
            assert_eq!(result.rows(&format!("SELECT count(*) FROM {table}")), ["1"]);
        }
        assert_eq!(
            result.seen(),
            ["Bakery -20 [bread, food]", "Shop -50 [home]"]
        );
    }
}

#[test]
fn text_that_looks_like_a_number_stays_as_it_is() {
    let (base, local, hub) = start();
    hub.sync("ACT", &NEW);
    local.sql("UPDATE sys_transactions SET notes = '0042' WHERE sf_id = '1'");
    local.sql("UPDATE sys_accounts SET nickname = '1.50'");
    let result = merged(&base, &local, &hub);
    let notes = "SELECT notes FROM sys_transactions WHERE sf_id = '1'";
    assert_eq!(result.rows(notes), ["0042"]);
    assert_eq!(result.rows("SELECT nickname FROM sys_accounts"), ["1.50"]);
}

#[test]
fn encrypted_databases_are_merged_too() {
    let key = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
    let (base, local, hub) = start_with(Some(key));
    local.sync("ACT", &NEW);
    hub.sync("ACT", &NEW);
    hub.tag("Kiosk", &["snack"]);
    let result = merged(&base, &local, &hub);
    assert!(is_encrypted_file(&result.path()));
    assert_eq!(result.seen().len(), 4);
    assert!(result.seen().contains(&"Kiosk -9 [snack]".to_string()));
    // Not without the key
    let (local, hub) = (local.copy(), hub.copy());
    let files = [&*base.path(), &local.path(), &hub.path()];
    assert!(Merge::new(files, None, false).is_err());
}

/// What turning on a password makes of a device's database, and of its copy of the
/// last one it had in common with the hub.
fn with_password(base: &Device, local: &Device) -> (Device, Device) {
    let copy = local.copy();
    let common = copy.dir.path().join(".treeline.base.duckdb");
    std::fs::copy(base.path(), &common).unwrap();
    let folder = copy.dir.path().to_path_buf();
    let encryption = EncryptionService::new(folder.clone(), copy.path());
    let backups = BackupService::new(folder, "treeline.duckdb".to_string());
    encryption.encrypt("a password", &backups).unwrap();
    let key = encryption.derive_key_for_connection("a password").unwrap();
    let key: Option<&'static str> = Some(key.leak());
    let [common, database] = [common, copy.path()].map(|path| std::fs::read(path).unwrap());
    (
        Device::of(Some(&common), key),
        Device::of(Some(&database), key),
    )
}

#[test]
fn turning_on_a_password_while_the_hub_has_changes() {
    let (base, local, hub) = start();
    hub.sync("ACT", &NEW);
    hub.tag("Kiosk", &["snack"]);
    local.tag("Shop", &["mine"]);
    let (encrypted_base, local) = with_password(&base, &local);
    // After restoring a backup, only the database itself can be encrypted.
    for base in [&encrypted_base, &base] {
        assert!(!is_encrypted_file(&hub.path()));
        let copies = [local.copy(), hub.copy()];
        let files = [&*base.path(), &copies[0].path(), &copies[1].path()];
        let merge = Merge::new(files, local.key, false).unwrap();
        assert_eq!(merge.report().summary.total_conflicts, 0);
        let result = Device::of(Some(&merge.finish(None).unwrap()), local.key);
        // What the hub gets is encrypted too.
        assert!(is_encrypted_file(&result.path()));
        let seen = result.seen();
        assert!(seen.contains(&"Kiosk -9 [snack]".to_string()), "{seen:?}");
        assert!(seen.contains(&"Shop -50 [mine]".to_string()), "{seen:?}");
        assert_eq!(seen.len(), 4);
    }
}

/// Numbers that look random but are the same every time
struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = (self.0)
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> Option<&'a T> {
        (!from.is_empty()).then(|| &from[self.below(from.len() as u64) as usize])
    }
}

const BANK: [&str; 3] = ["ACT", "NEW", "LATE"];

/// Everything the bank knows: 12 transactions in 3 accounts
fn bank_knows(account: &str, until: u64) -> Vec<(String, i64, String)> {
    let first = BANK.iter().position(|a| *a == account).unwrap() as u64;
    (0..until.min(12))
        .filter(|i| i % 3 == first)
        .map(|i| {
            let what = if i % 2 == 0 { "Bakery" } else { "Shop" };
            (i.to_string(), -10 - i as i64, format!("{what} {i}"))
        })
        .collect()
}

fn sync_all(device: &Device, accounts: &[&str], until: u64) {
    for account in accounts {
        let known = bank_knows(account, until);
        let known: Vec<_> = known.iter().map(|t| (&*t.0, t.1, &*t.2)).collect();
        device.sync(account, &known);
    }
}

/// Something somebody does. Returns what they did it to: a transaction with
/// everything it was split into, or an account.
fn do_something(device: &Device, who: &str, random: &mut Random) -> Option<String> {
    // By the bank's id if there is one, because that's the same on every device
    let name = "coalesce(p.sf_id, p.transaction_id, t.sf_id, t.transaction_id)";
    let visible = device.rows(&format!(
        "SELECT t.transaction_id || ' ' || {name} || ' ' || t.account_id
         FROM sys_transactions t LEFT JOIN sys_transactions p ON p.transaction_id = t.parent_transaction_id
         WHERE t.deleted_at IS NULL ORDER BY {name}, t.amount, t.description"
    ));
    let what = random.below(12);
    if what == 0 {
        let fields = TransactionFields {
            description: Some(format!("By {who} {}", random.below(1000))),
            notes: None,
            amount: Decimal::from(-3),
            transaction_date: day(),
            tags: vec![],
        };
        let accounts = device.rows("SELECT account_id FROM sys_accounts ORDER BY sf_id");
        let account = random.pick(&accounts)?;
        device.transactions().add(account, fields).unwrap();
        return Some(format!("account {}", bank_id_of(device, account)));
    }
    if what <= 2 {
        let accounts = device.rows("SELECT account_id FROM sys_accounts ORDER BY sf_id");
        let account = random.pick(&accounts)?;
        let bank_id = bank_id_of(device, account);
        if what == 1 && random.below(3) == 0 {
            device.repo.delete_account(account).unwrap();
        } else {
            let nickname = format!("{who} {}", random.below(3));
            device.sql(&format!(
                "UPDATE sys_accounts SET nickname = '{nickname}', updated_at = now()::TIMESTAMP
                 WHERE account_id = '{account}'"
            ));
        }
        return Some(format!("account {bank_id}"));
    }
    let row = random.pick(&visible)?.clone();
    let mut row = row.split(' ');
    let (id, name) = (row.next()?.to_string(), row.next()?.to_string());
    let service = device.transactions();
    match what {
        3..=5 => {
            let tag = ["kid's stuff", "a, b", "home"][random.below(3) as usize];
            let tags = vec![format!("{tag} {who}")];
            let transaction_id = id;
            service
                .set_tags(&[TagChange {
                    transaction_id,
                    tags,
                }])
                .unwrap();
        }
        6 | 7 => device.sql(&format!(
            "UPDATE sys_transactions SET notes = 'by {who}', updated_at = now()::TIMESTAMP
             WHERE transaction_id = '{id}'"
        )),
        8 => service.delete(&[id]).unwrap(),
        9 | 10 => {
            let whole = device.repo.get_transaction_by_id(&id).unwrap().unwrap();
            let first = Decimal::from(-1 - random.below(2) as i64);
            let part = |n: u32, amount| SplitPart {
                description: Some(format!("{name}/{who}{n}")),
                amount,
            };
            // A part can't be split again.
            let _ = service.split(&id, &[part(1, first), part(2, whole.amount - first)]);
        }
        _ => {
            let parent = device
                .repo
                .get_transaction_by_id(&id)
                .unwrap()
                .unwrap()
                .parent_transaction_id;
            if let Some(parent) = parent {
                service.unsplit(&parent).unwrap();
            }
        }
    }
    Some(format!("transaction {name}"))
}

fn bank_id_of(device: &Device, account: &str) -> String {
    let sql = format!("SELECT sf_id FROM sys_accounts WHERE account_id = '{account}'");
    device.rows(&sql).remove(0)
}

/// What each transaction looks like to people, with its parts if it's split. By the
/// bank's id, or by its own if it's not from the bank.
fn looks(device: &Device) -> HashMap<String, Vec<String>> {
    let rows = device.rows(
        "SELECT coalesce(p.sf_id, p.transaction_id, t.sf_id, t.transaction_id),
                string_agg(concat_ws('|', a.sf_id, t.description, t.amount::INTEGER,
                                     list_sort(coalesce(t.tags, []))::VARCHAR, t.notes),
                           '; ' ORDER BY t.description, t.amount)
         FROM sys_transactions t
         JOIN sys_accounts a USING (account_id)
         LEFT JOIN sys_transactions p ON p.transaction_id = t.parent_transaction_id
         WHERE t.deleted_at IS NULL GROUP BY 1",
    );
    rows.into_iter()
        .map(|row| {
            let (id, looks) = row.split_once(' ').unwrap();
            let looks = looks.split("; ").map(str::to_string).collect();
            (id.to_string(), looks)
        })
        .collect()
}

fn accounts(device: &Device) -> HashMap<String, Option<String>> {
    let rows = device.rows("SELECT sf_id, coalesce(nickname, '') FROM sys_accounts");
    rows.into_iter()
        .map(|row| {
            let (id, nickname) = row.split_once(' ').unwrap();
            (id.to_string(), Some(nickname.to_string()))
        })
        .collect()
}

/// One situation: both sides sync with the bank and do things, then it's merged.
/// Returns whether somebody had to decide. Every third time, a sync was cut off before:
/// both have more in common than the last common version says.
fn check(seed: u64) -> bool {
    let random = &mut Random(seed);
    let base = Device::new(None);
    let mut until = random.below(7);
    let mut known = vec!["ACT"];
    sync_all(&base, &known, until);
    for _ in 0..random.below(3) {
        do_something(&base, "before", random);
    }
    if random.below(2) == 0 {
        known.push("NEW");
    }
    if random.below(3) == 0 {
        known.push("LATE");
    }
    let start = base.copy();
    let cut_off = seed % 3 == 2;
    if cut_off {
        until += random.below(4);
        sync_all(&start, &known, until);
        for _ in 0..random.below(3) {
            do_something(&start, "before", random);
        }
    }
    until += random.below(6);

    let devices = [("mine", start.copy()), ("hub", start.copy())];
    let mut touched: Vec<HashSet<String>> = Vec::new();
    for (who, device) in &devices {
        let mut did = HashSet::new();
        for _ in 0..random.below(3) {
            did.extend(do_something(device, who, random));
        }
        if random.below(4) > 0 {
            // Not everybody is as far.
            let until = until - random.below(2).min(until);
            let gone = |id: &&str| {
                accounts(&start).contains_key(*id) && !accounts(device).contains_key(*id)
            };
            let syncs: Vec<&str> = known.iter().filter(|a| !gone(a)).copied().collect();
            sync_all(device, &syncs, until);
        }
        for _ in 0..random.below(4) {
            did.extend(do_something(device, who, random));
        }
        touched.push(did);
    }
    let [(_, mine), (_, hub)] = devices;

    let merge = compare(&base, &mine, &hub);
    let asked = questions(&merge);
    let account_of = |id: &str| {
        let row = |d: &Device| {
            d.rows(&format!(
                "SELECT a.sf_id FROM sys_transactions t JOIN sys_accounts a USING (account_id)
                 WHERE t.sf_id = '{id}' OR t.transaction_id = '{id}'"
            ))
        };
        [&start, &mine, &hub].iter().flat_map(|d| row(d)).next()
    };
    let same_thing = touched[0].iter().any(|a| {
        touched[1].iter().any(|b| {
            let account = |what: &str| match what.split_once(' ').unwrap() {
                ("account", id) => (true, Some(id.to_string())),
                (_, id) => (false, account_of(id)),
            };
            a == b || ((account(a).0 || account(b).0) && account(a).1 == account(b).1)
        })
    });
    if !asked.is_empty() {
        // Nobody knows who changed something that isn't in the last common version.
        let nobody_knows = cut_off && touched.iter().any(|did| !did.is_empty());
        assert!(
            same_thing || nobody_knows,
            "seed {seed} asked for no reason: {asked:?} {touched:?}"
        );
    }

    let winner = match (asked.is_empty(), random.below(2)) {
        (true, _) => None,
        (_, 0) => Some(Side::A),
        _ => Some(Side::B),
    };
    let context = format!("seed {seed}, {winner:?} for {asked:?}, {touched:?}");
    if std::env::var("MERGE_SHOW").is_ok() {
        println!("{context}\n{:#?}", merge.merge.report().tables);
    }
    let result = merge.finish(winner);
    let result = result.unwrap_or_else(|e| panic!("{e:#}, {context}"));

    // Nothing is there twice
    for table in ["sys_transactions", "sys_accounts"] {
        let twice = format!(
            "SELECT sf_id FROM {table} WHERE sf_id IS NOT NULL GROUP BY 1 HAVING count(*) > 1"
        );
        assert!(
            result.rows(&twice).is_empty(),
            "duplicates in {table}, {context}"
        );
    }

    // An account nobody disagrees about is as whoever changed it last had it
    let (was, a, b, now) = (
        accounts(&start),
        accounts(&mine),
        accounts(&hub),
        accounts(&result),
    );
    for id in BANK {
        let get = |of: &HashMap<String, Option<String>>| of.get(id).cloned();
        let (was, a, b, now) = (get(&was), get(&a), get(&b), get(&now));
        let before = was
            .clone()
            .or(a.clone().and(b.clone()).map(|_| Some(String::new())));
        // One that's only on one side can be new there, or removed on the other. If the
        // last common version can't tell, it stays.
        let same = format!("SELECT account_id FROM sys_accounts WHERE sf_id = '{id}'");
        let known = base.rows(&same) == start.rows(&same);
        match winner {
            None if !known && a.is_none() => assert_eq!(now, b, "account {id}, {context}"),
            None if !known && b.is_none() => assert_eq!(now, a, "account {id}, {context}"),
            None if a == before => assert_eq!(now, b, "account {id}, {context}"),
            None if b == before => assert_eq!(now, a, "account {id}, {context}"),
            _ => assert!(now == a || now == b, "account {id}: {now:?}, {context}"),
        }
    }

    // A transaction looks like it does on one of the sides, and with the changes from
    // both if they're different things. In any case it's worth the same.
    let (was, a, b, now) = (looks(&start), looks(&mine), looks(&hub), looks(&result));
    let worth = |looks: Option<&Vec<String>>| {
        let amount = |part: &String| part.split('|').nth(2).unwrap().parse::<i64>().unwrap();
        looks.map(|parts| parts.iter().map(amount).sum::<i64>())
    };
    let ids: HashSet<&String> = [&was, &a, &b, &now].iter().flat_map(|l| l.keys()).collect();
    for id in ids {
        let (was, a, b, now) = (was.get(id), a.get(id), b.get(id), now.get(id));
        let told = |device: &Device| {
            let sql = format!(
                "SELECT 1 FROM sys_transactions WHERE sf_id = '{id}' OR transaction_id = '{id}'"
            );
            !device.rows(&sql).is_empty()
        };
        let context = format!("transaction {id}: {was:?} {a:?} {b:?} -> {now:?}, {context}");
        // Unless each side deleted another part of a split. Then both are gone.
        let part = |of: &String| of.split('|').nth(1).unwrap().to_string();
        let parts = |of: Option<&Vec<String>>| -> HashSet<String> {
            of.into_iter().flatten().map(part).collect()
        };
        let (all, left) = (parts(was), &parts(a) & &parts(b));
        let deleted_some = parts(a).is_subset(&all) && parts(b).is_subset(&all);
        assert!(
            worth(now) == worth(a)
                || worth(now) == worth(b)
                || (deleted_some && parts(now) == left),
            "worth something else, {context}"
        );
        // Then the answer can also be for what only one of them changed.
        if cut_off && winner.is_some() {
            continue;
        }
        // Each tag and note on its own, for one that's still in one piece
        if let (Some([was]), Some([a]), Some([b]), Some([now])) = (
            was.map(Vec::as_slice),
            a.map(Vec::as_slice),
            b.map(Vec::as_slice),
            now.map(Vec::as_slice),
        ) {
            let part = [was, a, b, now].iter().any(|looks| looks.contains('/'));
            for field in (0..5).filter(|_| !part) {
                let get = |of: &String| of.split('|').nth(field).map(str::to_string);
                let (was, a, b, now) = (get(was), get(a), get(b), get(now));
                let expected = match winner {
                    _ if a == was => b,
                    _ if b == was || winner != Some(Side::B) => a,
                    _ => b,
                };
                assert_eq!(now, expected, "field {field}, {context}");
            }
        }
        let account = account_of(id).unwrap();
        let untouched = |did: &HashSet<String>| {
            !did.contains(&format!("transaction {id}"))
                && !did.contains(&format!("account {account}"))
        };
        match (untouched(&touched[0]), untouched(&touched[1])) {
            // Not lost, wherever it came from
            (true, true) => assert_eq!(now, if told(&hub) { b } else { a }, "{context}"),
            (true, false) if told(&hub) => assert_eq!(now, b, "{context}"),
            (false, true) if told(&mine) => assert_eq!(now, a, "{context}"),
            _ => {}
        }
    }

    // It's settled now
    let again = compare(&result, &result, &result);
    assert!(!again.merge.has_changes(), "{context}");
    !asked.is_empty()
}

/// After changing how things are merged, try many more: MERGE_SEEDS=2000. One that
/// fails says its number. MERGE_SEED=<number> MERGE_SEEDS=1 MERGE_SHOW=1 shows it.
#[test]
fn whatever_two_devices_do_nothing_is_lost_or_there_twice() {
    let from = std::env::var("MERGE_SEED").map_or(0, |s| s.parse().unwrap());
    let count = std::env::var("MERGE_SEEDS").map_or(20, |s| s.parse().unwrap());
    // Each core takes the next one.
    let next = AtomicU64::new(from);
    let asked: usize = std::thread::scope(|threads| {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let work = (0..cores).map(|_| {
            threads.spawn(|| {
                let seeds = std::iter::repeat_with(|| next.fetch_add(1, Ordering::Relaxed));
                let seeds = seeds.take_while(|seed| *seed < from + count);
                seeds.filter(|seed| check(*seed)).count()
            })
        });
        let work: Vec<_> = work.collect();
        work.into_iter().map(|w| w.join().unwrap()).sum()
    });
    println!("{asked} of {count} needed a decision");
}
