//! Importing whole files the way banks write them, up to what ends up stored.

use std::sync::Arc;

use rust_decimal::Decimal;
use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::config::ColumnMappings;
use treeline_core::domain::BalanceSnapshot;
use treeline_core::services::import::ImportResult;
use treeline_core::services::{
    AccountFields, AccountService, CsvLayout, ImportOptions, ImportService, NumberFormat,
    SplitPart, TagService, TransactionService,
};

fn new_account(
    repo: &Arc<DuckDbRepository>,
    name: &str,
    kind: Option<&str>,
    currency: &str,
) -> String {
    let fields = AccountFields::new(name, kind);
    let service = AccountService::new(repo.clone());
    service.create(fields, currency, None).unwrap()
}

struct Bank {
    dir: TempDir,
    repo: Arc<DuckDbRepository>,
    service: ImportService,
    account: String,
}

impl Bank {
    fn new(currency: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let path = dir.path().to_path_buf();
        let repo = Arc::new(DuckDbRepository::new(&path.join("data.duckdb"), None).unwrap());
        repo.ensure_schema().unwrap();
        let service = ImportService::new(repo.clone(), path);
        let account = new_account(&repo, "Checking", None, currency);
        Self {
            dir,
            repo,
            service,
            account,
        }
    }

    /// Import with the columns Treeline finds by itself.
    fn try_import(
        &self,
        csv: impl AsRef<[u8]>,
        options: ImportOptions,
        preview: bool,
    ) -> anyhow::Result<ImportResult> {
        let file = self.dir.path().join("bank.csv");
        std::fs::write(&file, csv).unwrap();
        let CsvLayout {
            columns: found,
            headers,
            ..
        } = CsvLayout::read(&file, Some(options.skip_rows))?;
        let mappings = ColumnMappings {
            date: found.date.unwrap_or_default(),
            amount: found.amount.unwrap_or_default(),
            description: found.description,
            debit: found.debit,
            credit: found.credit,
            balance: headers.into_iter().find(|h| h == "Balance"),
            category: None,
        };
        self.service
            .import(&file, &self.account, &mappings, &options, preview)
    }

    /// Import with everything Treeline works out by itself, as the app and `tl` do.
    fn import_by_itself(&self, csv: &str, with_categories: bool) -> ImportResult {
        let file = self.dir.path().join("bank.csv");
        std::fs::write(&file, csv).unwrap();
        let layout = CsvLayout::read(&file, None).unwrap();
        let found = layout.columns;
        let mappings = ColumnMappings {
            date: found.date.expect("a date column"),
            amount: found.amount.unwrap_or_default(),
            description: found.description,
            debit: found.debit,
            credit: found.credit,
            balance: found.balance,
            category: found.category.filter(|_| with_categories),
        };
        let (rows, format) = (layout.skip_rows, layout.number_format);
        let signs = self
            .service
            .detect_signs(&file, &self.account, &mappings, rows, format)
            .unwrap();
        let options = ImportOptions {
            flip_signs: signs.flip_signs,
            debit_negative: signs.debit_negative,
            skip_rows: rows,
            number_format: format,
            ..Default::default()
        };
        self.service
            .import(&file, &self.account, &mappings, &options, false)
            .unwrap()
    }

    fn import(&self, csv: impl AsRef<[u8]>) -> ImportResult {
        self.try_import(csv, ImportOptions::default(), false)
            .unwrap()
    }

    fn rows(&self, sql: &str) -> Vec<String> {
        let result = self.repo.execute_query(sql).unwrap();
        result
            .rows
            .iter()
            .map(|r| {
                let cells = r
                    .iter()
                    .map(|v| v.as_str().map_or(v.to_string(), String::from));
                cells.collect::<Vec<_>>().join(" ")
            })
            .collect()
    }

    fn transactions(&self) -> Vec<String> {
        self.rows(
            "SELECT transaction_date::VARCHAR, amount::DECIMAL(18,2)::VARCHAR, description
             FROM sys_transactions ORDER BY transaction_date, amount",
        )
    }

    fn balances(&self) -> Vec<String> {
        self.rows(
            "SELECT snapshot_time::DATE::VARCHAR, balance::DECIMAL(18,2)::VARCHAR
             FROM sys_balance_snapshots ORDER BY 1, 2",
        )
    }
}

#[test]
fn day_first_dates_are_read_the_same_way_in_the_whole_file() {
    let bank = Bank::new("USD");
    bank.import("Date,Amount,Description\n05/04/2026,-1.00,A\n13/04/2026,-2.00,B\n");
    assert_eq!(
        bank.transactions(),
        ["2026-04-05 -1.00 A", "2026-04-13 -2.00 B"]
    );
}

#[test]
fn the_currency_decides_dates_that_could_be_either() {
    for (currency, expected) in [("USD", "2026-05-04 -1.00 A"), ("GBP", "2026-04-05 -1.00 A")] {
        let bank = Bank::new(currency);
        bank.import("Date,Amount,Description\n05/04/2026,-1.00,A\n");
        assert_eq!(bank.transactions(), [expected]);
    }
}

#[test]
fn short_years_are_in_this_century() {
    let bank = Bank::new("USD");
    bank.import("Date,Amount,Description\n04/05/26,-1.00,A\n");
    assert_eq!(bank.transactions(), ["2026-04-05 -1.00 A"]);
}

#[test]
fn every_way_to_write_a_minus_is_spending() {
    let bank = Bank::new("USD");
    bank.import(
        "Date,Amount,Description\n2026-04-01,\u{2212}5.00,A\n2026-04-02,5.00-,B\n2026-04-03,5.00 DR,C\n",
    );
    assert_eq!(
        bank.transactions(),
        [
            "2026-04-01 -5.00 A",
            "2026-04-02 -5.00 B",
            "2026-04-03 -5.00 C"
        ]
    );
}

#[test]
fn flipping_signs_leaves_marked_amounts_alone() {
    let bank = Bank::new("USD");
    let options = ImportOptions {
        flip_signs: true,
        ..Default::default()
    };
    let csv = "Date,Amount,Description\n2026-04-01,20.00,SHOP\n2026-04-02,20.00 CR,PAYMENT\n";
    bank.try_import(csv, options, false).unwrap();
    assert_eq!(
        bank.transactions(),
        ["2026-04-01 -20.00 SHOP", "2026-04-02 20.00 PAYMENT"]
    );
}

#[test]
fn rows_may_end_with_a_comma() {
    let bank = Bank::new("USD");
    bank.import(
        "Posting Date,Description,Amount,Balance\n04/01/2026,\"SHOP\",-10.00,90.00,\n04/02/2026,PAY,50.00,140.00,\n",
    );
    assert_eq!(
        bank.transactions(),
        ["2026-04-01 -10.00 SHOP", "2026-04-02 50.00 PAY"]
    );
}

#[test]
fn rows_with_shifted_columns_are_reported_and_not_imported() {
    let bank = Bank::new("USD");
    let result =
        bank.import("Date,Description,Amount\n2026-04-01,SHOP, INC,-10.00\n2026-04-02,PAY,50.00\n");
    assert_eq!(bank.transactions(), ["2026-04-02 50.00 PAY"]);
    assert_eq!((result.unreadable, result.skipped), (1, 1));
    assert_eq!(result.first_unreadable.unwrap().line, 2);
}

#[test]
fn the_line_that_cant_be_read_is_the_one_an_editor_shows() {
    let csv = "Bank of Somewhere\nDate,Amount,Description\n2026-04-01,-1.00,\"two\nlines\"\n\n2026-04-02,?,B\n";
    for csv in [csv.to_string(), csv.replace('\n', "\r\n")] {
        let bank = Bank::new("USD");
        let options = ImportOptions {
            skip_rows: 1,
            ..Default::default()
        };
        let result = bank.try_import(&csv, options, false).unwrap();
        assert_eq!(result.first_unreadable.unwrap().line, 6, "{csv:?}");
    }
}

#[test]
fn a_quote_that_never_closes_is_reported() {
    let bank = Bank::new("USD");
    let result = bank.import(
        "Date,Amount,Description\n2026-04-01,-1.00,A\n2026-04-02,-2.00,\"B\n2026-04-03,-3.00,C\n",
    );
    assert_eq!(bank.transactions(), ["2026-04-01 -1.00 A"]);
    assert_eq!(result.first_unreadable.unwrap().line, 3);
}

#[test]
fn older_text_encodings_keep_their_rows() {
    let bank = Bank::new("USD");
    bank.import(b"Date,Amount,Description\n2026-04-01,-3.00,Caf\xe9\n2026-04-02,-4.00,Shop\n");
    assert_eq!(
        bank.transactions(),
        ["2026-04-01 -3.00 Café", "2026-04-02 -4.00 Shop"]
    );
}

#[test]
fn a_european_file_needs_only_its_number_format() {
    let bank = Bank::new("EUR");
    let csv = "Date;Amount;Description\n05.04.2026;-1.234,50;Rent\n";
    let options = |number_format| ImportOptions {
        number_format,
        ..Default::default()
    };
    let error = bank
        .try_import(csv, options(NumberFormat::Us), false)
        .unwrap_err();
    assert!(error.to_string().contains("number format"), "{error}");
    assert!(!error.to_string().contains("1.234"), "{error}");
    assert!(bank.transactions().is_empty());

    bank.try_import(csv, options(NumberFormat::Eu), false)
        .unwrap();
    assert_eq!(bank.transactions(), ["2026-04-05 -1234.50 Rent"]);
}

#[test]
fn a_description_isnt_a_credit_column() {
    let bank = Bank::new("USD");
    let options = ImportOptions {
        debit_negative: true,
        ..Default::default()
    };
    let csv = "Date,Debit,Credit,Description\n2026-04-01,12.00,,SHOP\n2026-04-02,,500.00,PAYROLL 7208987070\n";
    bank.try_import(csv, options, false).unwrap();
    assert_eq!(
        bank.transactions(),
        [
            "2026-04-01 -12.00 SHOP",
            "2026-04-02 500.00 PAYROLL 7208987070"
        ]
    );
}

#[test]
fn debit_and_credit_amounts_are_both_found() {
    let bank = Bank::new("USD");
    bank.import(
        "Date,Description,Debit Amount,Credit Amount\n2026-04-01,SHOP,-12.00,\n2026-04-02,PAY,,500.00\n",
    );
    assert_eq!(
        bank.transactions(),
        ["2026-04-01 -12.00 SHOP", "2026-04-02 500.00 PAY"]
    );
}

#[test]
fn an_unreadable_debit_isnt_imported_as_its_zero_credit() {
    let bank = Bank::new("USD");
    let result = bank.import(
        "Date,Debit,Credit\n2026-04-01,\"-12,50\",0\n2026-04-02,0,\"99,50\"\n2026-04-03,-,5.00\n2026-04-04,-6.00,0\n",
    );
    assert_eq!(result.unreadable, 2);
    let amounts = "SELECT amount::DECIMAL(18,2)::VARCHAR FROM sys_transactions ORDER BY amount";
    assert_eq!(bank.rows(amounts), ["-6.00", "5.00"]);
}

#[test]
fn a_missing_column_is_an_error() {
    let bank = Bank::new("USD");
    let file = bank.dir.path().join("bank.csv");
    std::fs::write(&file, "Date,Money In\n2026-04-01,5.00\n").unwrap();
    let mappings = ColumnMappings {
        debit: Some("Money Out".into()),
        credit: Some("Money In".into()),
        ..Default::default()
    };
    let error = bank
        .service
        .import(&file, &bank.account, &mappings, &Default::default(), false)
        .unwrap_err();
    assert!(
        error.to_string().contains("'Money Out' not found"),
        "{error}"
    );
}

/// The same days, written oldest first and newest first
const OLDEST_FIRST: &str = "Date,Amount,Description,Balance
2026-04-01,100.00,pay,100.00
2026-04-02,-20.00,morning,80.00
2026-04-02,-10.00,evening,70.00
";
const NEWEST_FIRST: &str = "Date,Amount,Description,Balance
2026-04-02,-10.00,evening,70.00
2026-04-02,-20.00,morning,80.00
2026-04-01,100.00,pay,100.00
";

#[test]
fn a_day_ends_with_its_last_balance() {
    let one_day = "Date,Amount,Description,Balance
2026-04-02,-10.00,evening,70.00
2026-04-02,-20.00,morning,80.00
";
    let same_amounts = "Date,Amount,Description,Balance
2026-04-02,-5.00,evening,70.00
2026-04-02,-5.00,noon,75.00
2026-04-02,-5.00,morning,80.00
";
    for (csv, expected) in [
        (OLDEST_FIRST, vec!["2026-04-01 100.00", "2026-04-02 70.00"]),
        (NEWEST_FIRST, vec!["2026-04-01 100.00", "2026-04-02 70.00"]),
        (one_day, vec!["2026-04-02 70.00"]),
        (same_amounts, vec!["2026-04-02 70.00"]),
    ] {
        let bank = Bank::new("USD");
        bank.import(csv);
        assert_eq!(bank.balances(), expected, "{csv}");
    }
}

#[test]
fn a_preview_works_out_the_same_balances_in_either_order() {
    let without_balance = |csv: &str| -> String {
        let lines = csv.lines().map(|l| l.rsplit_once(',').unwrap().0);
        lines.collect::<Vec<_>>().join("\n")
    };
    for csv in [OLDEST_FIRST, NEWEST_FIRST] {
        let bank = Bank::new("USD");
        let options = ImportOptions {
            anchor_balance: Some("70".parse().unwrap()),
            anchor_date: "2026-04-02".parse().ok(),
            ..Default::default()
        };
        let result = bank
            .try_import(without_balance(csv), options, true)
            .unwrap();
        let shown: Vec<_> = result
            .transactions
            .unwrap()
            .into_iter()
            .map(|t| (t.description.unwrap(), t.balance.unwrap()))
            .collect();
        let shown: Vec<_> = shown
            .iter()
            .map(|(d, b)| (d.as_str(), b.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("evening", "70.00"),
                ("morning", "80.00"),
                ("pay", "100.00")
            ],
            "{csv}"
        );
    }
}

#[test]
fn importing_again_adds_only_whats_new() {
    let bank = Bank::new("USD");
    bank.import(OLDEST_FIRST);
    let again = bank.import(format!("{OLDEST_FIRST}2026-04-03,-5.00,snack,65.00\n"));
    assert_eq!((again.imported, again.skipped, again.unreadable), (1, 3, 0));
    assert_eq!(bank.transactions().len(), 4);
    assert_eq!(bank.balances().len(), 3);
}

fn save_balance(bank: &Bank, day: &str, balance: &str, source: &str) {
    let time = format!("{day}T23:59:59.999999").parse().unwrap();
    let snapshot = BalanceSnapshot::new(&bank.account, balance.parse().unwrap(), time, source);
    bank.repo.add_balance_snapshot(&snapshot).unwrap();
}

/// Every balance with its source
fn sources(bank: &Bank) -> Vec<String> {
    bank.rows(
        "SELECT snapshot_time::DATE::VARCHAR, balance::DECIMAL(18,2)::VARCHAR, source
         FROM sys_balance_snapshots ORDER BY 1, 2",
    )
}

#[test]
fn a_file_is_right_about_the_days_it_covers() {
    let with_balances = "Date,Amount,Description,Balance
2026-04-01,100.00,pay,600.00
2026-04-02,-20.00,morning,580.00
2026-04-05,-5.50,snack,574.50
";
    let without = "Date,Amount,Description\n2026-04-01,100.00,pay\n2026-04-02,-20.00,morning\n2026-04-05,-5.50,snack\n";
    for (csv, anchor, source) in [
        (with_balances, None, "csv_import"),
        (without, Some("574.50"), "backfill"),
    ] {
        let bank = Bank::new("USD");
        save_balance(&bank, "2026-01-15", "5000", "manual"); // before the file
        save_balance(&bank, "2026-04-01", "600", "sync"); // agrees
        save_balance(&bank, "2026-04-02", "40", "sync");
        save_balance(&bank, "2026-04-03", "580", "sync"); // agrees, no transactions
        save_balance(&bank, "2026-04-04", "75", "manual");
        save_balance(&bank, "2026-04-05", "80", "csv_import");
        save_balance(&bank, "2026-04-20", "900", "sync"); // after it
        let before = sources(&bank);

        let options = || ImportOptions {
            anchor_balance: anchor.map(|b| b.parse().unwrap()),
            anchor_date: "2026-04-05".parse().ok(),
            ..Default::default()
        };
        // The preview says what's going to happen, and doesn't do it.
        let preview = bank.try_import(csv, options(), true).unwrap();
        let shown: Vec<String> = preview
            .balance_changes
            .iter()
            .map(|c| {
                let new = c.balance.as_deref().unwrap_or("removed");
                format!("{} {} {new}", c.date, c.existing)
            })
            .collect();
        assert_eq!(
            shown,
            [
                "2026-04-05 80.00 574.50",
                "2026-04-04 75.00 removed",
                "2026-04-02 40.00 580.00"
            ]
        );
        assert_eq!(sources(&bank), before);
        assert!(bank.transactions().is_empty());

        // Someone may want only the transactions.
        let keep = ImportOptions {
            keep_balances: true,
            ..options()
        };
        let kept = bank.try_import(csv, keep, false).unwrap();
        assert_eq!((kept.imported, kept.balance_snapshots_created), (3, 0));
        assert_eq!(sources(&bank), before);
        bank.service.undo(&kept.undo.unwrap()).unwrap();

        let result = bank.try_import(csv, options(), false).unwrap();
        assert_eq!(result.balances_replaced, 3);
        assert_eq!(result.balance_changes, preview.balance_changes);
        assert_eq!(
            result.balance_snapshots_created,
            preview.balance_snapshots_created
        );
        let after = [
            "2026-01-15 5000.00 manual".to_string(),
            "2026-04-01 600.00 sync".to_string(),
            format!("2026-04-02 580.00 {source}"),
            "2026-04-03 580.00 sync".to_string(),
            format!("2026-04-05 574.50 {source}"),
            "2026-04-20 900.00 sync".to_string(),
        ];
        assert_eq!(sources(&bank), after, "{csv}");

        // Again: nothing left to do.
        let again = bank.try_import(csv, options(), false).unwrap();
        assert_eq!(
            (
                again.imported,
                again.balance_snapshots_created,
                again.balances_replaced
            ),
            (0, 0, 0)
        );

        bank.service.undo(&again.undo.unwrap()).unwrap();
        assert_eq!(sources(&bank), after);
        bank.service.undo(&result.undo.unwrap()).unwrap();
        assert_eq!(sources(&bank), before);
        assert!(bank.transactions().is_empty());
    }
}

/// Two balances with the same id, which the database refuses
fn impossible_balances(bank: &Bank) -> Vec<BalanceSnapshot> {
    let time = "2026-04-01T12:00:00".parse().unwrap();
    vec![BalanceSnapshot::new(&bank.account, 5.into(), time, "sync"); 2]
}

#[test]
fn balances_written_with_sql_are_replaced_and_put_back() {
    // AI tools choose their own ids.
    let bank = Bank::new("USD");
    save_balance(&bank, "2026-04-02", "40", "manual");
    let by_hand = "UPDATE sys_balance_snapshots SET snapshot_id = 'manual-2026-04-02'";
    bank.repo.execute_sql(by_hand).unwrap();
    let ids = || bank.rows("SELECT snapshot_id FROM sys_balance_snapshots");
    let before = sources(&bank);

    let csv = "Date,Amount,Description,Balance\n2026-04-02,-20.00,shop,580.00\n";
    let result = bank.import(csv);
    assert_eq!(sources(&bank), ["2026-04-02 580.00 csv_import"]);

    bank.service.undo(&result.undo.unwrap()).unwrap();
    assert_eq!(sources(&bank), before);
    assert_eq!(ids(), ["manual-2026-04-02"]);
}

/// AI tools choose their own ids.
fn add_with_sql(bank: &Bank, id: &str, day: &str, amount: i64) {
    let account = &bank.account;
    let sql = format!(
        "INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date, tags, created_at, updated_at)
         VALUES ('{id}', '{account}', {amount}, 'roof', '{day}', '{day}', [], now()::TIMESTAMP, now()::TIMESTAMP)"
    );
    bank.repo.execute_sql(&sql).unwrap();
}

#[test]
fn recalculating_counts_transactions_written_with_sql() {
    let bank = Bank::new("USD");
    save_balance(&bank, "2026-04-01", "0", "sync");
    add_with_sql(&bank, "roof-2026", "2026-04-02", -30);
    let service = treeline_core::services::BalanceService::new(bank.repo.clone());
    let day = "2026-04-30".parse().unwrap();
    service
        .backfill_execute(&bank.account, 70.into(), day, None, None)
        .unwrap();
    assert_eq!(bank.balances(), ["2026-04-01 100.00", "2026-04-02 70.00"]);
}

#[test]
fn transactions_written_with_sql_can_be_changed() {
    let bank = Bank::new("USD");
    add_with_sql(&bank, "roof-2026", "2026-04-02", -30);
    let tags = TagService::new(bank.repo.clone());
    for replace in [false, true] {
        let result = tags.apply_tags(&["roof-2026".to_string()], &["home".to_string()], replace);
        assert_eq!(result.unwrap().succeeded, 1);
        let result = tags.apply_tags(&["roof-2025".to_string()], &["home".to_string()], replace);
        assert_eq!(result.unwrap().failed, 1);
    }

    let service = TransactionService::new(bank.repo.clone());
    let part = |amount: i64| SplitPart {
        amount: amount.into(),
        description: None,
    };
    let parts = service.split("roof-2026", &[part(-10), part(-20)]).unwrap();
    assert_eq!(parts[0].tags, ["home"]);
    service.unsplit("roof-2026").unwrap();
    assert_eq!(
        bank.rows("SELECT transaction_id FROM transactions"),
        ["roof-2026"]
    );
}

#[test]
fn accounts_written_with_sql_work_like_any_other() {
    let mut bank = Bank::new("USD");
    let sql =
        "INSERT INTO sys_accounts (account_id, name, currency, is_manual, created_at, updated_at)
               VALUES ('my-house', 'House', 'USD', true, now()::TIMESTAMP, now()::TIMESTAMP)";
    bank.repo.execute_sql(sql).unwrap();
    assert_eq!(bank.repo.get_accounts().unwrap().len(), 2);
    for name in ["my-house", "House"] {
        assert_eq!(bank.service.resolve_account(name).unwrap(), "my-house");
    }
    bank.account = "my-house".to_string();
    let csv = "Date,Amount,Description,Balance\n2026-04-03,-5.00,paint,95.00\n";
    assert_eq!(bank.import(csv).imported, 1);
    assert_eq!(bank.import(csv).imported, 0);
    assert_eq!(bank.balances(), ["2026-04-03 95.00"]);
}

#[test]
fn nothing_changes_when_balances_cant_be_saved() {
    let bank = Bank::new("USD");
    save_balance(&bank, "2026-04-02", "40", "sync");
    let result = bank.import(OLDEST_FIRST);
    let undo = result.undo.unwrap();
    let before = (bank.transactions(), sources(&bank));
    let impossible = impossible_balances(&bank);

    // Undoing an import
    bank.repo
        .undo_import(&undo.batch_id, &undo.balances_added, &impossible)
        .unwrap_err();
    assert_eq!((bank.transactions(), sources(&bank)), before);

    // Recalculate
    let (first, last) = ("2026-04-01".parse(), "2026-04-30".parse());
    bank.repo
        .replace_balances_between(&bank.account, first.unwrap(), last.unwrap(), &impossible)
        .unwrap_err();
    assert_eq!((bank.transactions(), sources(&bank)), before);

    // Importing
    let mut transactions = bank
        .repo
        .get_transactions_by_account(&bank.account)
        .unwrap();
    for tx in &mut transactions {
        tx.id = uuid::Uuid::new_v4().to_string();
    }
    bank.repo
        .save_import(&transactions, &undo.balances_added, &impossible)
        .unwrap_err();
    assert_eq!((bank.transactions(), sources(&bank)), before);
}

#[test]
fn recalculating_shows_what_a_day_ended_on() {
    let bank = Bank::new("USD");
    for (time, balance) in [("08:00:00", 10), ("20:00:00", 30), ("12:00:00", 20)] {
        let time = format!("2026-04-01T{time}").parse().unwrap();
        let snapshot = BalanceSnapshot::new(&bank.account, balance.into(), time, "sync");
        bank.repo.add_balance_snapshot(&snapshot).unwrap();
    }
    let service = treeline_core::services::BalanceService::new(bank.repo.clone());
    let day = "2026-04-01".parse().unwrap();
    let preview = service
        .backfill_preview(&bank.account, 50.into(), day, None, None)
        .unwrap();
    assert_eq!(preview.len(), 1);
    assert_eq!(preview[0].existing_balance, Some(30.0));

    let result = service
        .backfill_execute(&bank.account, 50.into(), day, None, None)
        .unwrap();
    assert_eq!((result.snapshots_created, result.snapshots_updated), (1, 3));
    assert_eq!(bank.balances(), ["2026-04-01 50.00"]);
}

#[test]
fn a_file_with_half_a_day_doesnt_correct_the_whole_day() {
    let bank = Bank::new("USD");
    bank.import(OLDEST_FIRST);
    let until_noon = OLDEST_FIRST.replace("2026-04-02,-10.00,evening,70.00\n", "");
    bank.import(&until_noon);
    assert_eq!(bank.balances(), ["2026-04-01 100.00", "2026-04-02 70.00"]);

    // The other way around, the whole day wins.
    let bank = Bank::new("USD");
    bank.import(&until_noon);
    assert_eq!(bank.balances(), ["2026-04-01 100.00", "2026-04-02 80.00"]);
    bank.import(OLDEST_FIRST);
    assert_eq!(bank.balances(), ["2026-04-01 100.00", "2026-04-02 70.00"]);
}

#[test]
fn a_transaction_moved_by_hand_doesnt_make_a_file_look_incomplete() {
    let bank = Bank::new("USD");
    let options = ImportOptions {
        keep_balances: true,
        ..Default::default()
    };
    bank.try_import(OLDEST_FIRST, options, false).unwrap();
    let moved = "UPDATE sys_transactions SET transaction_date = '2026-04-01' WHERE amount = -20";
    bank.repo.execute_sql(moved).unwrap();
    bank.import(OLDEST_FIRST);
    assert_eq!(bank.balances(), ["2026-04-01 100.00", "2026-04-02 70.00"]);
}

#[test]
fn what_a_credit_card_file_says_you_owe_is_negative() {
    let owed = "Date,Amount,Description,Balance
2026-04-01,100.00,SHOP,600.00
2026-04-03,-200.00,PAYMENT,400.00
2026-04-05,25.00,CAFE,425.00
";
    // The same card, from a bank that counts debt as negative
    let negative = "Date,Amount,Description,Balance
2026-04-01,-100.00,SHOP,-600.00
2026-04-03,200.00,PAYMENT,-400.00
2026-04-05,-25.00,CAFE,-425.00
";
    let one_row = "Date,Amount,Description,Balance\n2026-04-05,25.00,CAFE,425.00\n";
    let overpaid = "Date,Amount,Description,Balance
2026-04-01,-30.00,SHOP,20.00
2026-04-03,-15.00,CAFE,5.00
";
    let all = vec![
        "2026-04-01 -600.00",
        "2026-04-03 -400.00",
        "2026-04-05 -425.00",
    ];
    for (csv, flip_signs, card, expected) in [
        (owed, true, true, all.clone()),
        (negative, false, true, all),
        (one_row, true, true, vec!["2026-04-05 -425.00"]),
        (
            overpaid,
            false,
            true,
            vec!["2026-04-01 20.00", "2026-04-03 5.00"],
        ),
        // Only for cards and loans: money in the bank is positive.
        (one_row, true, false, vec!["2026-04-05 425.00"]),
    ] {
        let mut bank = Bank::new("USD");
        if card {
            bank.account = new_account(&bank.repo, "Card", Some("credit"), "USD");
        }
        // From the bank. It agrees, so it's left alone.
        if card && csv != overpaid {
            save_balance(&bank, "2026-04-05", "-425", "sync");
        }
        let options = ImportOptions {
            flip_signs,
            ..Default::default()
        };
        let result = bank.try_import(csv, options, false).unwrap();
        assert_eq!(result.balance_changes, [], "{csv}");
        assert_eq!(bank.balances(), expected, "{csv}");
    }
}

#[test]
fn the_balances_an_account_has_tell_what_a_file_means() {
    let owed = "Date,Amount,Description,Balance
2026-04-01,100.00,SHOP,600.00
2026-04-03,-200.00,PAYMENT,400.00
2026-04-05,25.00,CAFE,425.00
";
    let options = || ImportOptions {
        flip_signs: true,
        ..Default::default()
    };
    // A synced card is an ordinary account until someone says that it's a card.
    let bank = Bank::new("USD");
    save_balance(&bank, "2026-04-03", "-400", "sync");
    save_balance(&bank, "2026-04-04", "-400", "sync");
    save_balance(&bank, "2026-04-05", "-99", "manual");
    let result = bank.try_import(owed, options(), false).unwrap();
    assert_eq!(result.balances_replaced, 1);
    assert_eq!(
        sources(&bank),
        [
            "2026-04-01 -600.00 csv_import",
            "2026-04-03 -400.00 sync",
            "2026-04-04 -400.00 sync",
            "2026-04-05 -425.00 csv_import"
        ]
    );

    // Older versions saved what the file said. That's corrected, unlike what a
    // bank says about a card that's overpaid.
    let mut bank = Bank::new("USD");
    bank.account = new_account(&bank.repo, "Card", Some("credit"), "USD");
    save_balance(&bank, "2026-04-03", "400", "csv_import");
    let result = bank.try_import(owed, options(), false).unwrap();
    assert_eq!(result.balances_replaced, 1);
    assert_eq!(
        bank.balances(),
        [
            "2026-04-01 -600.00",
            "2026-04-03 -400.00",
            "2026-04-05 -425.00"
        ]
    );
    save_balance(&bank, "2026-05-01", "20", "sync");
    let overpaid = "Date,Amount,Description,Balance\n2026-05-01,-445.00,PAYMENT,20.00\n";
    let result = bank.try_import(overpaid, options(), false).unwrap();
    assert_eq!(result.balances_replaced, 0);
    assert_eq!(bank.balances()[3], "2026-05-01 20.00");
}

#[test]
fn what_you_type_for_a_card_is_what_you_owe() {
    let csv = "Date,Amount\n2026-04-01,-100.00\n2026-04-03,-25.00\n";
    let day = "2026-04-03".parse().unwrap();
    for (typed, card, expected) in [
        ("425", true, ["2026-04-01 -400.00", "2026-04-03 -425.00"]),
        ("-425", true, ["2026-04-01 -400.00", "2026-04-03 -425.00"]),
        ("425", false, ["2026-04-01 450.00", "2026-04-03 425.00"]),
        ("-425", false, ["2026-04-01 -400.00", "2026-04-03 -425.00"]),
    ] {
        let mut bank = Bank::new("USD");
        if card {
            bank.account = new_account(&bank.repo, "Card", Some("credit"), "USD");
        }
        let typed: Decimal = typed.parse().unwrap();
        let options = || ImportOptions {
            anchor_balance: Some(typed),
            anchor_date: Some(day),
            ..Default::default()
        };
        let shown = bank
            .try_import(csv, options(), true)
            .unwrap()
            .transactions
            .unwrap();
        let shown: Vec<_> = shown
            .iter()
            .rev()
            .map(|t| format!("{} {}", t.date, t.balance.as_ref().unwrap()))
            .collect();
        assert_eq!(shown, expected, "import preview, {typed}");
        bank.try_import(csv, options(), false).unwrap();
        assert_eq!(bank.balances(), expected, "import, {typed}");

        let balances = treeline_core::services::BalanceService::new(bank.repo.clone());
        let preview = balances
            .backfill_preview(&bank.account, typed, day, None, None)
            .unwrap();
        for p in preview {
            assert_eq!(p.existing_balance, Some(p.balance), "recalculate, {typed}");
        }
        balances
            .backfill_execute(&bank.account, typed, day, None, None)
            .unwrap();
        assert_eq!(bank.balances(), expected, "recalculate, {typed}");
    }
}

#[test]
fn a_corrected_ending_balance_corrects_the_days_before_it() {
    let bank = Bank::new("USD");
    let csv = "Date,Amount\n2026-04-01,100.00\n2026-04-03,-5.00\n";
    // Between the file and the balance there's a transaction from elsewhere.
    bank.import("Date,Amount\n2026-04-04,-1.00\n");
    for (balance, expected) in [
        ("500", ["506.00", "501.00", "500.00", "500.00"]),
        ("600", ["606.00", "601.00", "600.00", "600.00"]),
    ] {
        let options = ImportOptions {
            anchor_balance: balance.parse().ok(),
            anchor_date: "2026-04-05".parse().ok(),
            ..Default::default()
        };
        bank.try_import(csv, options, false).unwrap();
        let days = ["2026-04-01", "2026-04-03", "2026-04-04", "2026-04-05"];
        let expected: Vec<_> = days
            .iter()
            .zip(expected)
            .map(|(d, b)| format!("{d} {b}"))
            .collect();
        assert_eq!(bank.balances(), expected);
    }
}

#[test]
fn calculated_balances_keep_their_cents() {
    let bank = Bank::new("USD");
    let options = ImportOptions {
        anchor_balance: "1000.10".parse().ok(),
        anchor_date: "2026-04-03".parse().ok(),
        ..Default::default()
    };
    let csv =
        "Date,Amount\n2026-04-01,2500.00\n2026-04-02,-12.99\n2026-04-03,-95.25\n2026-04-03,-0.49\n";
    bank.try_import(csv, options, false).unwrap();
    let expected = [
        "2026-04-01 1108.83",
        "2026-04-02 1095.84",
        "2026-04-03 1000.10",
    ];
    assert_eq!(bank.balances(), expected);

    let balances = treeline_core::services::BalanceService::new(bank.repo.clone());
    let (known, day) = ("1000.10".parse().unwrap(), "2026-04-03".parse().unwrap());
    let preview = balances
        .backfill_preview(&bank.account, known, day, None, None)
        .unwrap();
    let shown: Vec<f64> = preview.iter().map(|p| p.balance).collect();
    assert_eq!(shown, [1000.10, 1095.84, 1108.83]);
    balances
        .backfill_execute(&bank.account, known, day, None, None)
        .unwrap();
    assert_eq!(bank.balances(), expected);
}

/// Fingerprints tell which rows were imported before. If they'd change, importing
/// a file again would add everything in it twice. These are from 26.12.2601.
#[test]
fn fingerprints_never_change() {
    let mut bank = Bank::new("USD");
    let mut account = treeline_core::domain::Account::new("A");
    account.id = "11111111-1111-1111-1111-111111111111".to_string();
    bank.repo.upsert_account(&account).unwrap();
    bank.account = account.id.to_string();
    bank.import(
        "Date,Description,Amount
2026-04-01,ACME STORE #42,-50.00
2026-04-01,null PAYMENT 7208987070 null,-9.5
2026-04-01,PURCHASE XXXXXXXXXXXX1234 CAFÉ,1200
2026-04-01,,0
",
    );
    let mut saved: Vec<_> = bank
        .repo
        .get_transactions()
        .unwrap()
        .into_iter()
        .map(|t| t.csv_fingerprint.unwrap())
        .collect();
    saved.sort();
    assert_eq!(
        saved,
        [
            "608abc8ae181f25a",
            "6440d26f611e0e99",
            "7318e7506938789c",
            "79d76a2fe247b175"
        ]
    );
}

const CHASE_CARD: &str = "\
Transaction Date,Post Date,Description,Category,Type,Amount,Memo
12/27/2026,12/28/2026,SHELL OIL 57444212,Gas,Sale,-41.10,
12/26/2026,12/27/2026,WHOLEFDS LKW 10236,Food & Drink,Sale,-84.50,
12/20/2026,12/20/2026,Payment Thank You-Mobile,,Payment,125.60,
";
const AMEX: &str = "\
Date,Description,Amount
12/27/2026,SHELL OIL 57444212,41.10
12/26/2026,WHOLEFDS LKW 10236,84.50
12/20/2026,AUTOPAY PAYMENT - THANK YOU,-125.60
";
const CAPITAL_ONE: &str = "\
Transaction Date,Posted Date,Card No.,Description,Category,Debit,Credit
2026-12-27,2026-12-27,4321,SHELL OIL 57444212,Gas,41.10,
2026-12-26,2026-12-27,4321,WHOLEFDS LKW 10236,Merchandise,84.50,
2026-12-20,2026-12-20,4321,CAPITAL ONE AUTOPAY PYMT,Payment/Credit,,125.60
";

fn amounts(bank: &Bank) -> Vec<String> {
    bank.rows(
        "SELECT amount::DECIMAL(18,2)::VARCHAR FROM sys_transactions ORDER BY transaction_date",
    )
}

#[test]
fn card_purchases_are_negative_however_the_bank_writes_them() {
    for csv in [CHASE_CARD, AMEX, CAPITAL_ONE] {
        let mut bank = Bank::new("USD");
        bank.account = new_account(&bank.repo, "Card", Some("credit"), "USD");
        assert_eq!(bank.import_by_itself(csv, false).imported, 3);
        assert_eq!(amounts(&bank), ["125.60", "-84.50", "-41.10"], "{csv}");
    }
}

#[test]
fn only_a_card_has_its_signs_turned_around() {
    // Interest and deposits into a savings account
    let bank = Bank::new("USD");
    bank.import_by_itself(AMEX, false);
    assert_eq!(amounts(&bank), ["-125.60", "84.50", "41.10"]);

    // What's in a debit column is money out of any account.
    let bank = Bank::new("USD");
    bank.import_by_itself(CAPITAL_ONE, false);
    assert_eq!(amounts(&bank), ["125.60", "-84.50", "-41.10"]);
}

/// Otherwise the rows that both files have would be there twice.
#[test]
fn signs_stay_as_they_were_in_earlier_imports() {
    let mut bank = Bank::new("USD");
    bank.account = new_account(&bank.repo, "Card", Some("credit"), "USD");
    bank.import(AMEX); // as it is, like `tl` used to do
    assert_eq!(amounts(&bank), ["-125.60", "84.50", "41.10"]);
    assert_eq!(bank.import_by_itself(AMEX, false).imported, 0);

    let bank = Bank::new("USD");
    bank.import(CAPITAL_ONE);
    assert_eq!(bank.import_by_itself(CAPITAL_ONE, false).imported, 0);
}

#[test]
fn a_file_is_found_its_way_around_in() {
    // Bank of America: a summary first
    let bank_of_america = "\
Description,,Summary Amt.
Beginning balance as of 12/01/2026,,\"3,120.11\"
Total credits,,\"0.00\"
Ending balance as of 12/27/2026,,\"2,994.51\"

Date,Description,Amount,Running Bal.
12/01/2026,Beginning balance as of 12/01/2026,,\"3,120.11\"
12/26/2026,\"WHOLEFDS LKW 10236\",\"-84.50\",\"3,035.61\"
12/27/2026,\"SHELL OIL 57444212\",\"-41.10\",\"2,994.51\"
";
    // Wells Fargo: no headers
    let wells_fargo = "\
\"12/27/2026\",\"-41.10\",\"*\",\"\",\"SHELL OIL 57444212\"
\"12/26/2026\",\"-84.50\",\"*\",\"\",\"WHOLEFDS LKW 10236\"
";
    // No headers either, but a balance and a check number
    let with_balance = "\
12/27/2026,1041,SHELL OIL 57444212,-41.10,2994.51
12/26/2026,1040,WHOLEFDS LKW 10236,-84.50,3035.61
12/24/2026,1039,PAYROLL,1000.00,3120.11
";
    // Headers in another language
    let german = "\
Konto;Girokonto
Zeitraum;01.12.2026 - 27.12.2026

Buchungstag;Verwendungszweck;Betrag;W\u{e4}hrung;Kontostand
27.12.2026;SHELL OIL 57444212;-41,10;EUR;2.994,51
26.12.2026;WHOLEFDS LKW 10236;-84,50;EUR;3.035,61
24.12.2026;GEHALT;1.000,00;EUR;3.120,11
";
    for csv in [bank_of_america, wells_fargo, with_balance, german] {
        let bank = Bank::new("USD");
        bank.import_by_itself(csv, false);
        let rows = bank.transactions();
        assert_eq!(
            rows[rows.len().max(2) - 2..],
            [
                "2026-12-26 -84.50 WHOLEFDS LKW 10236",
                "2026-12-27 -41.10 SHELL OIL 57444212"
            ],
            "{csv}"
        );
        let balances = bank.balances();
        let expected = (csv != wells_fargo).then_some("2026-12-27 2994.51");
        assert_eq!(balances.last().map(String::as_str), expected, "{csv}");
    }
}

/// Two columns with amounts, and nothing that says which is which
#[test]
fn what_a_file_doesnt_tell_is_left_open() {
    let bank = Bank::new("USD");
    let file = bank.dir.path().join("bank.csv");
    let csv = "12/27/2026,SHELL OIL,41.10,38.05\n12/26/2026,WHOLEFDS,84.50,78.24\n12/25/2026,NETFLIX,15.49,14.34\n12/24/2026,CVS,9.10,8.43\n";
    std::fs::write(&file, csv).unwrap();
    let layout = CsvLayout::read(&file, None).unwrap();
    assert_eq!(layout.columns.date.as_deref(), Some("Column 1"));
    assert_eq!(layout.columns.description.as_deref(), Some("Column 2"));
    assert_eq!(layout.columns.amount, None);
}

#[test]
fn the_banks_categories_become_tags() {
    let tags = "SELECT coalesce(array_to_string(tags, ','), '') FROM sys_transactions ORDER BY transaction_date";
    let bank = Bank::new("USD");
    bank.import_by_itself(CHASE_CARD, true);
    assert_eq!(bank.rows(tags), ["", "food & drink", "gas"]);

    let bank = Bank::new("USD");
    bank.import_by_itself(CHASE_CARD, false);
    assert_eq!(bank.rows(tags), ["", "", ""]);
    // What's already there stays as it is.
    assert_eq!(bank.import_by_itself(CHASE_CARD, true).imported, 0);
    assert_eq!(bank.rows(tags), ["", "", ""]);
}
