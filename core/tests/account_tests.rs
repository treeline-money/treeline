//! Accounts and balances that people add and change themselves.

use std::sync::Arc;

use chrono::NaiveDate;
use tempfile::TempDir;
use treeline_core::services::{AccountFields, AccountService, BalanceService};
use treeline_core::{DuckDbRepository, TreelineContext};

fn fields(name: &str, classification: &str) -> AccountFields {
    AccountFields {
        name: name.to_string(),
        nickname: Some("  ".to_string()),
        institution_name: Some(" O'Neill ".to_string()),
        account_type: None,
        classification: classification.to_string(),
        currency: None,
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

fn in_currency(name: &str, currency: &str) -> AccountFields {
    AccountFields {
        currency: Some(currency.to_string()),
        ..fields(name, "asset")
    }
}

#[test]
fn an_account_can_have_another_currency_than_settings() {
    let (_dir, repo) = database(None);
    let service = AccountService::new(repo.clone());
    let currency = |id: &str| repo.get_account_by_id(id).unwrap().unwrap().currency;

    let id = service
        .create(in_currency("Nubank", " brl "), "EUR", None)
        .unwrap();
    assert_eq!(currency(&id), "BRL");
    // Not chosen, or cleared
    for nothing in [None, Some(" ".to_string())] {
        let nothing = AccountFields {
            currency: nothing,
            ..fields("N26", "asset")
        };
        let other = service.create(nothing.clone(), "eur", None).unwrap();
        assert_eq!(currency(&other), "EUR");
        service.edit(&id, nothing).unwrap();
        assert_eq!(currency(&id), "BRL", "it wasn't changed");
    }

    let balance = BalanceService::new(repo.clone());
    balance.add(&id, "100".parse().unwrap(), day()).unwrap();
    service.edit(&id, in_currency("Nubank", "eur")).unwrap();
    assert_eq!(currency(&id), "EUR");
    // It's what the amounts are in. They stay the same.
    let balances = repo.get_balance_snapshots(Some(&id)).unwrap();
    assert_eq!(balances[0].balance.to_string(), "100.00");

    for wrong in [
        "EURO",
        "E",
        "€",
        "E1R",
        "EU ",
        "ÉUR",
        "https://example.com/miles",
    ] {
        assert!(
            service.edit(&id, in_currency("x", wrong)).is_err(),
            "{wrong}"
        );
        assert!(service
            .create(in_currency("x", wrong), "USD", None)
            .is_err());
    }
    assert_eq!(currency(&id), "EUR");
}

/// Every sync gets it from there again.
#[test]
fn the_bank_says_what_currency_its_accounts_have() {
    let (_dir, repo) = database(None);
    let service = AccountService::new(repo.clone());
    for bank in ["sf_id", "lf_id"] {
        let id = service
            .create(in_currency(bank, "BRL"), "USD", None)
            .unwrap();
        repo.execute_sql(&format!(
            "UPDATE sys_accounts SET {bank} = 'A1' WHERE account_id = '{id}'"
        ))
        .unwrap();
        let error = service.edit(&id, in_currency("Mine", "EUR")).unwrap_err();
        assert!(error.to_string().contains("bank"), "{error}");
        let account = repo.get_account_by_id(&id).unwrap().unwrap();
        assert_eq!(
            (account.name.as_str(), account.currency.as_str()),
            (bank, "BRL")
        );

        // Everything else can be changed.
        for same in [None, Some("BRL".to_string())] {
            let renamed = AccountFields {
                currency: same,
                ..fields("Mine", "asset")
            };
            service.edit(&id, renamed).unwrap();
            let account = repo.get_account_by_id(&id).unwrap().unwrap();
            assert_eq!(
                (account.name.as_str(), account.currency.as_str()),
                ("Mine", "BRL")
            );
        }
    }
}

/// A computer with this currency in Settings, and accounts from before they had their own
fn from_before(currency: &str) -> (TempDir, impl Fn(&str) -> String) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("treeline.duckdb");
    let repo = DuckDbRepository::new(&path, None).unwrap();
    repo.ensure_schema().unwrap();
    for (id, bank, its_currency) in [
        ("giro", "NULL", "NULL"),
        ("cash", "NULL", "NULL"),
        ("bank", "'ACT-1'", "'USD'"),
    ] {
        repo.execute_sql(&format!(
            "INSERT INTO sys_accounts (account_id, name, currency, is_manual, sf_id, sf_currency)
             VALUES ('{id}', '{id}', 'USD', {bank} IS NULL, {bank}, {its_currency})"
        ))
        .unwrap();
    }
    repo.execute_sql(
        "INSERT INTO sys_transactions (transaction_id, account_id, amount, transaction_date, posted_date)
         VALUES ('rent', 'giro', -800, '2025-10-01', '2025-10-01')",
    )
    .unwrap();
    set_currency(&dir, currency);
    let currency_of = move |id: &str| repo.get_account_by_id(id).unwrap().unwrap().currency;
    (dir, currency_of)
}

fn set_currency(dir: &TempDir, currency: &str) {
    let settings = format!(r#"{{"app": {{"currency": "{currency}"}}}}"#);
    std::fs::write(dir.path().join("settings.json"), settings).unwrap();
}

fn start(dir: &TempDir) -> TreelineContext {
    TreelineContext::new(dir.path(), None).unwrap()
}

/// They all said USD, but were shown in the currency from Settings.
#[test]
fn accounts_from_before_get_the_currency_they_were_shown_in() {
    let (dir, currency_of) = from_before("EUR");
    let treeline = start(&dir);
    assert_eq!(currency_of("giro"), "EUR");
    assert_eq!(currency_of("cash"), "EUR");
    assert_eq!(currency_of("bank"), "USD");

    // From then on, it's up to people.
    let service = AccountService::new(treeline.repository.clone());
    for id in ["giro", "cash"] {
        service.edit(id, in_currency(id, "USD")).unwrap();
    }
    start(&dir);
    assert_eq!(currency_of("giro"), "USD");
    assert_eq!(currency_of("cash"), "USD");
}

#[test]
fn accounts_somebody_has_been_through_stay_as_they_are() {
    let (dir, currency_of) = from_before("EUR");
    let repo = DuckDbRepository::new(&dir.path().join("treeline.duckdb"), None).unwrap();
    repo.execute_sql("UPDATE sys_accounts SET currency = 'EUR' WHERE account_id = 'giro'")
        .unwrap();
    start(&dir);
    assert_eq!(currency_of("giro"), "EUR");
    assert_eq!(currency_of("cash"), "USD");
}

#[test]
fn another_currency_in_settings_later_changes_no_accounts() {
    for before in ["USD", "", "euro"] {
        let (dir, currency_of) = from_before(before);
        start(&dir);
        assert_eq!(currency_of("giro"), "USD");
        set_currency(&dir, "EUR");
        start(&dir);
        assert_eq!(currency_of("giro"), "USD");
    }
}
