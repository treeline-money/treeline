//! Adding, changing, splitting and deleting transactions.

use std::sync::Arc;

use rust_decimal::Decimal;
use tempfile::TempDir;
use treeline_core::services::{
    AccountFields, AccountService, QueryService, SplitPart, TagChange, TransactionFields,
    TransactionService,
};
use treeline_core::{DuckDbRepository, Transaction};

struct Ledger {
    _dir: TempDir,
    repo: Arc<DuckDbRepository>,
    service: TransactionService,
    account: String,
}

impl Ledger {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let repo = DuckDbRepository::new(&dir.path().join("data.duckdb"), None).unwrap();
        let repo = Arc::new(repo);
        repo.ensure_schema().unwrap();
        let account = AccountService::new(repo.clone())
            .create(AccountFields::new("Checking", None), "USD", None)
            .unwrap();
        let service = TransactionService::new(repo.clone());
        Self {
            _dir: dir,
            repo,
            service,
            account,
        }
    }

    fn add(&self, description: &str, amount: &str, tags: &[&str]) -> Transaction {
        let fields = fields(description, amount, tags);
        self.service.add(&self.account, fields).unwrap()
    }

    fn split(&self, id: &str, amounts: &[&str]) -> anyhow::Result<Vec<Transaction>> {
        let parts: Vec<_> = amounts
            .iter()
            .map(|amount| SplitPart {
                description: Some(format!("part {amount}")),
                amount: amount.parse().unwrap(),
            })
            .collect();
        self.service.split(id, &parts)
    }

    /// Everything that's shown, as "description amount [tags]"
    fn shown(&self) -> Vec<String> {
        let mut shown: Vec<_> = self
            .repo
            .get_transactions()
            .unwrap()
            .iter()
            .map(|t| {
                let description = t.description.as_deref().unwrap_or("");
                format!("{description} {} {:?}", t.amount, t.tags)
            })
            .collect();
        shown.sort();
        shown
    }

    fn total(&self) -> Decimal {
        let shown = self.repo.get_transactions().unwrap();
        shown.iter().map(|t| t.amount).sum()
    }
}

fn fields(description: &str, amount: &str, tags: &[&str]) -> TransactionFields {
    TransactionFields {
        description: Some(description.to_string()),
        notes: Some("a note".to_string()),
        amount: amount.parse().unwrap(),
        transaction_date: "2026-04-01".parse().unwrap(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
    }
}

#[test]
fn whats_filled_in_is_whats_stored() {
    let ledger = Ledger::new();
    let id = ledger.add("Lunch", "-12.34", &["kid's", "a, b"]).id;
    assert_eq!(ledger.shown(), [r#"Lunch -12.34 ["kid's", "a, b"]"#]);
    let stored = |id: &str| ledger.repo.get_transaction_by_id(id).unwrap().unwrap();
    assert!(stored(&id.to_string()).is_manual);

    let id = id.to_string();
    let changed = fields("It's dinner", "-20.05", &["new"]);
    ledger.service.edit(&id, &changed).unwrap();
    assert_eq!(ledger.shown(), [r#"It's dinner -20.05 ["new"]"#]);
    assert_eq!(stored(&id).notes.as_deref(), Some("a note"));

    let gone = ledger.service.edit("nothing", &changed).unwrap_err();
    assert!(gone.to_string().contains("doesn't exist"), "{gone}");
}

#[test]
fn tags_set_by_hand_dont_count_as_a_rules() {
    let ledger = Ledger::new();
    let [a, b, c] = ["a", "b", "c"].map(|name| ledger.add(name, "-1.00", &["old"]).id);
    ledger
        .repo
        .apply_rule(
            Some(&[a.clone(), b.clone(), c.clone()]),
            "true",
            &["rule".to_string()],
        )
        .unwrap();
    let change = |id: &str, tags: &[&str]| TagChange {
        transaction_id: id.to_string(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
    };
    ledger
        .service
        .set_tags(&[change(&a, &["it's", "x, y"]), change(&b, &[])])
        .unwrap();
    let shown = ledger.shown();
    assert_eq!(
        shown,
        [
            r#"a -1.00 ["it's", "x, y"]"#,
            "b -1.00 []",
            r#"c -1.00 ["old", "rule"]"#
        ]
    );
    let by_rule = |id: &String| {
        let tx = ledger.repo.get_transaction_by_id(&id.to_string()).unwrap();
        tx.unwrap().tags_auto_applied
    };
    assert_eq!([&a, &b, &c].map(by_rule), [false, false, true]);
}

#[test]
fn splitting_and_unsplitting_never_changes_the_total() {
    let ledger = Ledger::new();
    let whole = ledger.add("Costco", "-100.00", &["food"]).id.to_string();
    ledger.add("Pay", "50.00", &[]);
    let total = ledger.total();

    let parts = ledger.split(&whole, &["-70", "-30.00", "0"]).unwrap();
    assert_eq!(parts.len(), 2, "a part of 0 is left out");
    assert_eq!(
        ledger.shown(),
        [
            "Pay 50.00 []",
            r#"part -30.00 -30.00 ["food"]"#,
            r#"part -70 -70.00 ["food"]"#
        ]
    );
    assert_eq!(ledger.total(), total);
    let again = ledger
        .split(&parts[0].id.to_string(), &["-70"])
        .unwrap_err();
    assert!(again.to_string().contains("already part of a split"));

    ledger.service.unsplit(&whole).unwrap();
    assert_eq!(
        ledger.shown(),
        [r#"Costco -100.00 ["food"]"#, "Pay 50.00 []"]
    );
    assert_eq!(ledger.total(), total);
}

#[test]
fn a_split_that_isnt_right_changes_nothing() {
    let ledger = Ledger::new();
    let whole = ledger.add("Costco", "-100.00", &[]).id.to_string();
    for amounts in [&["-70", "-20"][..], &["100"], &["0"], &[]] {
        assert!(ledger.split(&whole, amounts).is_err(), "{amounts:?}");
    }
    assert!(ledger.split("nothing", &["1"]).is_err());
    assert!(ledger.service.unsplit("nothing").is_err());
    assert_eq!(ledger.shown(), ["Costco -100.00 []"]);

    // The parts can't be saved: the original has to stay.
    let mut orphan = ledger.repo.get_transactions().unwrap().remove(0);
    orphan.id = uuid::Uuid::new_v4().to_string();
    orphan.account_id = uuid::Uuid::new_v4().to_string();
    assert!(ledger.repo.split_transaction(&whole, &[orphan]).is_err());
    assert_eq!(ledger.shown(), ["Costco -100.00 []"]);
}

#[test]
fn deleting_hides_only_what_was_chosen() {
    let ledger = Ledger::new();
    let ids = ["a", "b", "c"].map(|name| ledger.add(name, "-1.00", &[]).id.to_string());
    ledger.service.delete(&ids[..2]).unwrap();
    ledger.service.delete(&[]).unwrap();
    assert_eq!(ledger.shown(), ["c -1.00 []"]);
}

/// An AI or a plugin can add rows with ids of its own.
#[test]
fn any_id_can_be_changed_and_deleted() {
    let ledger = Ledger::new();
    let sql = format!(
        "INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date)
         VALUES ('it''s-1', '{}', -5, 'x', '2026-04-01', '2026-04-01')",
        ledger.account
    );
    let queries = QueryService::new(ledger.repo.clone());
    queries.execute_sql(&sql).unwrap();
    let changed = fields("changed", "-6.00", &["t"]);
    ledger.service.edit("it's-1", &changed).unwrap();
    let change = TagChange {
        transaction_id: "it's-1".to_string(),
        tags: vec!["u".to_string()],
    };
    ledger.service.set_tags(&[change]).unwrap();
    let shown = "SELECT description, amount::VARCHAR, tags[1] FROM transactions";
    let rows = queries.execute_sql(shown).unwrap().rows;
    assert_eq!(
        rows,
        [["changed", "-6.00", "u"].map(serde_json::Value::from)]
    );
    ledger.service.delete(&["it's-1".to_string()]).unwrap();
    assert!(queries.execute_sql(shown).unwrap().rows.is_empty());
}
