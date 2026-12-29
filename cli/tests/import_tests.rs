//! `tl import`: which columns and settings it picks, and what it leaves behind.

mod common;

use std::io::Write;
use std::process::{Output, Stdio};

use common::Treeline;

/// Import from stdin into an account called Checking.
fn import(tl: &Treeline, csv: &str, args: &[&str]) -> Output {
    let base = [
        "import",
        "-",
        "--account",
        "Checking",
        "--create-if-not-exists",
    ];
    let temp = tl.path().join("temp");
    std::fs::create_dir_all(&temp).unwrap();
    let mut child = tl
        .command(&[&base[..], args].concat())
        .env("TMPDIR", &temp) // Mac and Linux
        .env("TMP", &temp) // Windows
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(csv.as_bytes()).unwrap();
    drop(stdin);
    child.wait_with_output().unwrap()
}

const AMOUNTS: &str =
    "SELECT string_agg(amount::DECIMAL(18,2)::VARCHAR, ' ' ORDER BY transaction_date) FROM sys_transactions";

#[test]
fn a_profile_remembers_its_number_format() {
    let tl = Treeline::new();
    let rent = |day| format!("Date,Amount,Description\n2026-04-{day},\"-1.234,56\",Rent\n");
    let first = import(
        &tl,
        &rent("01"),
        &["--number-format", "eu", "--save-profile", "bank"],
    );
    assert!(first.status.success(), "{first:?}");
    let second = import(&tl, &rent("02"), &["--profile", "bank"]);
    assert!(second.status.success(), "{second:?}");
    assert_eq!(tl.value(AMOUNTS), "-1234.56 -1234.56");
}

#[test]
fn the_amount_column_you_name_is_the_one_used() {
    let tl = Treeline::new();
    let csv = "Date,Value,Debit Card,Description\n2026-04-01,-9.00,1234,SHOP\n";
    let out = import(&tl, csv, &["--amount-column", "Value"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(tl.value(AMOUNTS), "-9.00");
}

#[test]
fn a_dry_run_or_a_failed_import_leaves_no_account_behind() {
    let tl = Treeline::new();
    let accounts = "SELECT count(*) FROM sys_accounts";
    let csv = "Date,Amount\n2026-04-01,-9.00\n";
    assert!(import(&tl, csv, &["--dry-run"]).status.success());
    assert_eq!(tl.number(accounts), 0);

    let european = "Date,Amount\n2026-04-01,\"-9,00\"\n";
    let failed = import(&tl, european, &["--number-format", "us"]);
    assert!(!failed.status.success(), "{failed:?}");
    assert_eq!(tl.number(accounts), 0);

    assert!(import(&tl, csv, &[]).status.success());
    assert_eq!(tl.number(accounts), 1);
}

#[test]
fn a_statement_from_stdin_isnt_left_on_the_computer() {
    let tl = Treeline::new();
    let csv = "Date,Amount\n2026-04-01,-9.00\n";
    assert!(import(&tl, csv, &[]).status.success());
    let left: Vec<_> = std::fs::read_dir(tl.path().join("temp"))
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|f| std::fs::read_to_string(f).is_ok_and(|t| t.contains("-9.00")))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn what_you_owe_on_a_card_can_be_typed_with_or_without_a_minus() {
    for typed in ["425", "-425"] {
        let tl = Treeline::new();
        let args = [
            "--account-type",
            "credit",
            "--anchor-balance",
            typed,
            "--anchor-date",
            "2026-04-01",
        ];
        let out = import(&tl, "Date,Amount\n2026-04-01,-9.00\n", &args);
        assert!(out.status.success(), "{out:?}");
        let saved = tl.value("SELECT balance::DECIMAL(18,2)::VARCHAR FROM sys_balance_snapshots");
        assert_eq!(saved, "-425.00", "typed as {typed}");
    }
}

#[test]
fn a_new_account_is_like_one_added_in_the_app() {
    let tl = Treeline::new();
    let out = import(
        &tl,
        "Date,Amount\n2026-04-01,-9.00\n",
        &["--currency", "eur"],
    );
    assert!(out.status.success(), "{out:?}");
    let saved = tl.value("SELECT currency || ' ' || is_manual FROM sys_accounts");
    assert_eq!(saved, "EUR true");
}

#[test]
fn a_name_two_accounts_have_doesnt_make_a_third_one() {
    let tl = Treeline::new();
    let csv = "Date,Amount\n2026-04-01,-9.00\n";
    assert!(import(&tl, csv, &[]).status.success());
    tl.tl(&[
        "query",
        "--allow-writes",
        "INSERT INTO sys_accounts SELECT * REPLACE ('other' AS account_id) FROM sys_accounts",
    ]);
    let out = import(&tl, csv, &[]);
    assert!(!out.status.success(), "{out:?}");
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(said.contains("Multiple accounts match"), "{said}");
    assert_eq!(tl.number("SELECT count(*) FROM sys_accounts"), 2);
}

#[test]
fn a_new_account_has_the_currency_you_name_or_the_one_from_settings() {
    let csv = "Date,Amount\n2026-04-01,-9.00\n";
    let settings = r#"{"app": {"currency": "EUR"}}"#;
    for (settings, args, expected) in [
        (None, &[][..], "USD"),
        (Some("{}"), &[], "USD"),
        (Some(settings), &[], "EUR"),
        (Some(settings), &["--currency", "brl"], "BRL"),
    ] {
        let tl = Treeline::new();
        if let Some(settings) = settings {
            std::fs::write(tl.path().join("settings.json"), settings).unwrap();
        }
        let out = import(&tl, csv, args);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(tl.value("SELECT currency FROM sys_accounts"), expected);
    }

    let tl = Treeline::new();
    let out = import(&tl, csv, &["--currency", "euros"]);
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(tl.number("SELECT count(*) FROM sys_accounts"), 0);
}

#[test]
fn a_file_needs_no_settings() {
    let tl = Treeline::new();
    let european =
        "Kontoauszug\n\nDatum;Text;Betrag\n2026-04-01;Kaffee;-9,00\n2026-04-02;Miete;-1.234,56\n";
    let out = import(&tl, european, &[]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(tl.value(AMOUNTS), "-9.00 -1234.56");
}

#[test]
fn purchases_with_a_card_are_negative_unless_you_say_otherwise() {
    let csv = "Date,Description,Amount\n2026-04-01,SHOP,9.00\n2026-04-02,CAFE,4.00\n";
    for (args, amounts, said) in [
        (vec![], "-9.00 -4.00", true),
        (vec!["--flip-signs"], "-9.00 -4.00", false),
        (vec!["--flip-signs=false"], "9.00 4.00", false),
    ] {
        let tl = Treeline::new();
        let out = import(
            &tl,
            csv,
            &[&["--account-type", "credit"], &args[..]].concat(),
        );
        assert!(out.status.success(), "{out:?}");
        assert_eq!(tl.value(AMOUNTS), amounts, "{args:?}");
        let message = String::from_utf8_lossy(&out.stderr).contains("signs");
        assert_eq!(message, said, "{out:?}");
    }
}

#[test]
fn a_column_can_become_tags() {
    let tl = Treeline::new();
    let csv = "Date,Description,Amount,Category\n2026-04-01,SHOP,-9.00,Groceries\n";
    let out = import(&tl, csv, &["--category-column", "Category"]);
    assert!(out.status.success(), "{out:?}");
    let tags = "SELECT array_to_string(tags, ',') FROM sys_transactions";
    assert_eq!(tl.value(tags), "groceries");
}

/// Such as a card's file, when nobody said that the account is a card
#[test]
fn only_income_is_worth_a_question() {
    let tl = Treeline::new();
    let rows: String = (1..=6)
        .map(|day| format!("2026-04-0{day},SHOP,9.00\n"))
        .collect();
    let out = import(
        &tl,
        &format!("Date,Description,Amount\n{rows}"),
        &["--dry-run"],
    );
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--flip-signs"),
        "{out:?}"
    );
}
