//! Accounts and balances that people add and change themselves.

use std::sync::Arc;

use chrono::NaiveDate;
use tempfile::TempDir;
use treeline_core::services::{AccountFields, AccountService, BalanceService};
use treeline_core::DuckDbRepository;

fn fields(name: &str, classification: &str) -> AccountFields {
    AccountFields {
        name: name.to_string(),
        nickname: Some("  ".to_string()),
        institution_name: Some(" O'Neill ".to_string()),
        account_type: None,
        classification: classification.to_string(),
    }
}

fn day() -> NaiveDate {
    "2026-04-01".parse().unwrap()
}

fn database(key: Option<&str>) -> (TempDir, Arc<DuckDbRepository>) {
    let dir = TempDir::new().unwrap();
    let repo = DuckDbRepository::new(&dir.path().join("data.duckdb"), key).unwrap();
    repo.ensure_schema().unwrap();
    (dir, Arc::new(repo))
}

#[test]
fn an_account_is_added_with_its_balance() {
    let key = "ab".repeat(32);
    for key in [None, Some(key.as_str())] {
        let (_dir, repo) = database(key);
        let service = AccountService::new(repo.clone());
        for (classification, typed, stored) in [
            ("asset", "-20.50", "-20.50"),
            ("asset", "1234.56", "1234.56"),
            ("liability", "500", "-500.00"),
            ("liability", "-500", "-500.00"),
        ] {
            let typed = Some(typed.parse().unwrap());
            let id = service
                .create(
                    fields(" Mom's ", classification),
                    "eur",
                    typed.map(|typed| (typed, day())),
                )
                .unwrap();
            let account = repo.get_account_by_id(&id).unwrap().unwrap();
            assert_eq!(account.name, "Mom's");
            assert_eq!(account.nickname, None);
            assert_eq!(account.institution_name.as_deref(), Some("O'Neill"));
            assert_eq!(account.classification.as_deref(), Some(classification));
            assert_eq!(account.currency, "EUR");
            assert!(account.is_manual);
            let balances = repo.get_balance_snapshots(Some(&id)).unwrap();
            assert_eq!(balances.len(), 1);
            assert_eq!(balances[0].balance.to_string(), stored);
            assert_eq!(balances[0].snapshot_time.date(), day());
        }
        let id = service.create(fields("Empty", "asset"), "USD", None);
        let balances = repo.get_balance_snapshots(Some(&id.unwrap())).unwrap();
        assert!(balances.is_empty());
    }
}

#[test]
fn whats_changed_is_checked_first() {
    let (_dir, repo) = database(None);
    let service = AccountService::new(repo.clone());
    let id = service
        .create(fields("Visa", "asset"), "USD", None)
        .unwrap();
    let card = AccountFields {
        nickname: Some("Card".to_string()),
        institution_name: None,
        account_type: Some("credit".to_string()),
        ..fields("Visa 2", "liability")
    };
    service.edit(&id, card).unwrap();
    let account = repo.get_account_by_id(&id).unwrap().unwrap();
    assert_eq!(account.name, "Visa 2");
    assert_eq!(account.nickname.as_deref(), Some("Card"));
    assert_eq!(account.institution_name, None);
    assert!(account.is_liability());

    assert!(service.edit(&id, fields(" ", "asset")).is_err());
    assert!(service.edit(&id, fields("x", "debt")).is_err());
    assert!(service.edit("nothing", fields("x", "asset")).is_err());
    assert!(service.create(fields("", "asset"), "USD", None).is_err());
    assert_eq!(repo.get_accounts().unwrap().len(), 1);
    assert_eq!(repo.get_accounts().unwrap()[0].name, "Visa 2");

    // From now on, a balance is what's owed.
    let balances = BalanceService::new(repo.clone());
    balances.add(&id, "75".parse().unwrap(), day()).unwrap();
    let saved = repo.get_balance_snapshots(Some(&id)).unwrap();
    assert_eq!(saved[0].balance.to_string(), "-75.00");
    assert!(balances
        .add("nothing", "1".parse().unwrap(), day())
        .is_err());
    balances.delete(&saved[0].id.to_string()).unwrap();
    assert!(repo.get_balance_snapshots(Some(&id)).unwrap().is_empty());
}
