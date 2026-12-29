//! Import service - CSV transaction import

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use anyhow::{Context, Result};
use chrono::NaiveDate;
use regex::Regex;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::adapters::duckdb::DuckDbRepository;
use crate::config::{ColumnMappings, Config, ImportOptions as ConfigImportOptions, ImportProfile};
use crate::domain::{Account, BalanceSnapshot, Transaction};
use crate::services::balance::end_of_day;
use crate::services::csv_file::{parse_amount, Amount, CsvFile, DateFormat};
use crate::services::{CompactService, TagService};

/// Number format for parsing amounts
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum NumberFormat {
    /// US format: 1,234.56 (comma=thousands, dot=decimal)
    #[default]
    Us,
    /// European format: 1.234,56 (dot=thousands, comma=decimal)
    Eu,
    /// European format with space thousands: 1 234,56
    EuSpace,
}

impl NumberFormat {
    pub fn from_str(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "eu" => NumberFormat::Eu,
            "eu_space" => NumberFormat::EuSpace,
            _ => NumberFormat::Us,
        }
    }
}

impl Serialize for NumberFormat {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl std::fmt::Display for NumberFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NumberFormat::Us => write!(f, "us"),
            NumberFormat::Eu => write!(f, "eu"),
            NumberFormat::EuSpace => write!(f, "eu_space"),
        }
    }
}

/// Import options for CSV processing
#[derive(Debug, Default)]
pub struct ImportOptions {
    /// Negate debit values when debits are positive in CSV
    pub debit_negative: bool,
    /// Flip signs on all amounts (for credit card statements)
    pub flip_signs: bool,
    /// Number of rows to skip before the header row
    pub skip_rows: u32,
    /// Number format for parsing amounts
    pub number_format: NumberFormat,
    /// A known balance, to work out each day's balance when the file has none.
    /// For a credit card or loan it's what's owed, see `Account::stored_balance`.
    pub anchor_balance: Option<Decimal>,
    /// The day that balance is from
    pub anchor_date: Option<NaiveDate>,
    /// Import only the transactions, and leave the balances of the account alone
    pub keep_balances: bool,
}

/// Import service for CSV imports
pub struct ImportService {
    repository: Arc<DuckDbRepository>,
    tag_service: TagService,
    treeline_dir: PathBuf,
}

impl ImportService {
    pub fn new(repository: Arc<DuckDbRepository>, treeline_dir: PathBuf) -> Self {
        let tag_service = TagService::new(repository.clone());
        Self {
            repository,
            tag_service,
            treeline_dir,
        }
    }

    pub(super) fn repository(&self) -> &Arc<DuckDbRepository> {
        &self.repository
    }

    pub(super) fn treeline_dir(&self) -> &Path {
        &self.treeline_dir
    }

    /// Import transactions from CSV
    pub fn import(
        &self,
        file_path: &Path,
        account_id: &str,
        mappings: &ColumnMappings,
        options: &ImportOptions,
        preview_only: bool,
    ) -> Result<ImportResult> {
        let account = self
            .repository
            .get_account_by_id(account_id)?
            .context("Account not found")?;

        let file = CsvFile::read(file_path, options.skip_rows)?;

        let FileRows {
            rows: mut parsed,
            unreadable,
            first_unreadable,
        } = read_transactions(&file, &account, mappings, options)?;

        if newest_first(&parsed, account.is_liability()) {
            parsed.reverse();
        }
        let existing = self.repository.get_balance_snapshots(Some(account_id))?;
        let opposite = if account.is_liability() {
            shows_debt(&parsed, &existing)
        } else {
            has_opposite_signs(&parsed, &existing).unwrap_or(false)
        };
        if opposite {
            for (_, balance) in &mut parsed {
                *balance = balance.map(|b| -b);
            }
        }

        // Track end-of-day balances: for each date, store the last balance seen
        let mut end_of_day_balances: HashMap<NaiveDate, Decimal> = HashMap::new();
        for (tx, balance) in &parsed {
            if let Some(balance) = balance {
                end_of_day_balances.insert(tx.transaction_date, *balance);
            }
        }
        // Per-row balance for preview display
        let preview_balances: Vec<Option<String>> = parsed
            .iter()
            .map(|(_, balance)| balance.map(|b| b.to_string()))
            .collect();
        let transactions: Vec<Transaction> = parsed.into_iter().map(|(tx, _)| tx).collect();

        // Track discovered count (valid transactions before deduplication)
        let discovered = transactions.len() as i64;
        let fingerprints_checked = discovered;

        // Generate batch ID for this import
        let batch_id = format!("import_{}", chrono::Utc::now().format("%Y%m%d_%H%M%S%6f"));

        let anchor = options
            .anchor_balance
            .map(|typed| account.stored_balance(typed))
            .zip(options.anchor_date);
        let is_new = self.find_new(&transactions)?;
        let new = is_new.iter().filter(|new| **new).count() as i64;
        let mut plan = self.plan_balances(
            account_id,
            &transactions,
            &is_new,
            end_of_day_balances,
            anchor,
            existing,
        )?;

        // For preview mode, return all parsed transactions without deduplication
        // User wants to see what's in the CSV, not what will be imported
        if preview_only {
            // If anchor balance is provided and no balance column exists, calculate balances
            let calculate_from = anchor.filter(|_| preview_balances.iter().all(|b| b.is_none()));
            let final_preview_balances = if let Some((anchor_balance, anchor_date)) = calculate_from
            {
                // Calculate per-transaction running balance (like a bank statement)
                // This shows the balance AFTER each transaction

                // Get unique dates, sorted
                let mut unique_dates: Vec<NaiveDate> =
                    transactions.iter().map(|t| t.transaction_date).collect();
                unique_dates.sort();
                unique_dates.dedup();

                // Calculate the opening balance for each day by working backwards from anchor
                // Closing balance on anchor_date = anchor_balance
                // Opening balance = closing - sum(transactions on that day)
                let mut day_opening_balance: HashMap<NaiveDate, Decimal> = HashMap::new();
                let mut closing_balance = anchor_balance;

                for date in unique_dates.iter().rev() {
                    if *date > anchor_date {
                        continue; // Skip dates after anchor
                    }

                    // Sum of transactions on this date
                    let day_sum: Decimal = transactions
                        .iter()
                        .filter(|t| t.transaction_date == *date)
                        .map(|t| t.amount)
                        .sum();

                    let opening = closing_balance - day_sum;
                    day_opening_balance.insert(*date, opening);

                    // Previous day's closing = this day's opening
                    closing_balance = opening;
                }

                // Calculate per-transaction running balance
                // For each date, start with opening balance and add each transaction
                let mut tx_balances: Vec<Option<String>> = vec![None; transactions.len()];

                for date in &unique_dates {
                    if *date > anchor_date {
                        continue;
                    }

                    let mut balance = *day_opening_balance.get(date).unwrap_or(&Decimal::ZERO);

                    // Process transactions for this date in CSV order (original order)
                    for (idx, tx) in transactions.iter().enumerate() {
                        if tx.transaction_date == *date {
                            balance += tx.amount;
                            tx_balances[idx] = Some(balance.to_string());
                        }
                    }
                }

                tx_balances
            } else {
                preview_balances
            };

            // Sort transactions by date for preview display so running balance flows logically
            // Then reverse so newest is first (standard bank statement order)
            let mut sorted_indices: Vec<usize> = (0..transactions.len()).collect();
            sorted_indices.sort_by_key(|&i| transactions[i].transaction_date);
            sorted_indices.reverse(); // Newest first

            return Ok(ImportResult {
                batch_id,
                discovered,
                new,
                imported: 0, // Not importing in preview
                skipped: unreadable,
                unreadable,
                first_unreadable,
                fingerprints_checked: 0, // Not checking in preview
                balance_snapshots_created: plan.new.len() as i64,
                balances_replaced: plan.replaced.len() as i64,
                balance_changes: plan.changes(),
                undo: None,
                preview: true,
                transactions: Some(
                    sorted_indices
                        .iter()
                        .map(|&i| {
                            let t = &transactions[i];
                            TransactionPreview {
                                date: t.transaction_date.to_string(),
                                amount: t.amount.to_string(),
                                description: t.description.clone(),
                                balance: final_preview_balances.get(i).cloned().flatten(),
                                tags: t.tags.clone(),
                            }
                        })
                        .collect(),
                ),
            });
        }

        if let (true, Some(first)) = (transactions.is_empty(), &first_unreadable) {
            anyhow::bail!("None of the rows could be read. {}", first);
        }

        let duplicate_count = discovered - new;
        let mut new_transactions: Vec<Transaction> = transactions
            .into_iter()
            .zip(&is_new)
            .filter_map(|(tx, new)| new.then_some(tx))
            .collect();

        let imported = new_transactions.len() as i64;

        // Add batch_id to each transaction before inserting
        for tx in &mut new_transactions {
            // Use dedicated csv_batch_id column
            tx.csv_batch_id = Some(batch_id.clone());
        }

        // Collect IDs for auto-tagging
        let new_tx_ids: Vec<String> = new_transactions.iter().map(|tx| tx.id.clone()).collect();

        // A preview still shows what they would become.
        if options.keep_balances {
            plan = BalancePlan::default();
        }
        let old: Vec<String> = plan.replaced.iter().map(|s| s.id.clone()).collect();
        self.repository
            .save_import(&new_transactions, &old, &plan.new)?;

        // Apply auto-tag rules to newly imported transactions
        if !new_tx_ids.is_empty() {
            // Best-effort tagging - don't fail import if rules fail
            if let Err(e) = self.tag_service.apply_auto_tag_rules(&new_tx_ids) {
                eprintln!("Warning: your rules couldn't tag what was imported: {}", e);
            }
        }

        // Best-effort auto-compact after a real import. Failures here shouldn't
        // bubble up and fail the import itself.
        if let Err(e) = CompactService::new(self.repository.clone()).compact() {
            eprintln!("Warning: auto-compact after import failed: {}", e);
        }

        Ok(ImportResult {
            batch_id: batch_id.clone(),
            discovered,
            new,
            imported,
            skipped: unreadable + duplicate_count,
            unreadable,
            first_unreadable,
            fingerprints_checked,
            balance_snapshots_created: plan.new.len() as i64,
            balances_replaced: plan.replaced.len() as i64,
            balance_changes: plan.changes(),
            undo: Some(UndoImport {
                batch_id,
                balances_added: plan.new.iter().map(|s| s.id.clone()).collect(),
                balances_replaced: plan.replaced,
            }),
            preview: false,
            transactions: None,
        })
    }

    /// Which transactions aren't in the database yet. Counts them, because the
    /// same one can be in a file more than once: if a file has 3 identical rows
    /// and the database has 1, 2 are new.
    fn find_new(&self, transactions: &[Transaction]) -> Result<Vec<bool>> {
        let fingerprints: Vec<&String> = transactions
            .iter()
            .filter_map(|tx| tx.csv_fingerprint.as_ref())
            .collect();
        let mut left: HashMap<&String, usize> = HashMap::new();
        for fingerprint in &fingerprints {
            *left.entry(fingerprint).or_default() += 1;
        }
        let unique: Vec<String> = left.keys().map(|f| f.to_string()).collect();
        for (fingerprint, count) in &self.repository.get_csv_fingerprint_counts(&unique)? {
            if let Some(left) = left.get_mut(fingerprint) {
                *left = left.saturating_sub(*count);
            }
        }
        Ok(transactions
            .iter()
            .map(|tx| match tx.csv_fingerprint.as_ref() {
                Some(fingerprint) => {
                    let left = left.get_mut(fingerprint).unwrap();
                    let new = *left > 0;
                    *left = left.saturating_sub(1);
                    new
                }
                None => true,
            })
            .collect())
    }

    /// What the days in a file ended on. For those days the file is right: other
    /// balances in between that don't agree with it are replaced, or the history
    /// would jump back and forth. Balances from before the file stay.
    fn plan_balances(
        &self,
        account_id: &str,
        transactions: &[Transaction],
        is_new: &[bool],
        end_of_day_balances: HashMap<NaiveDate, Decimal>,
        known: Option<(Decimal, NaiveDate)>,
        existing: Vec<BalanceSnapshot>,
    ) -> Result<BalancePlan> {
        let mut in_file: HashMap<NaiveDate, usize> = HashMap::new();
        let mut in_account = self.repository.count_csv_transactions_by_day(account_id)?;
        for (tx, new) in transactions.iter().zip(is_new) {
            *in_file.entry(tx.transaction_date).or_default() += 1;
            *in_account.entry(tx.transaction_date).or_default() += *new as usize;
        }
        // A file can stop halfway through its last day. If another one has more of
        // that day, it knows better how the day ended.
        let whole_day = |date: &NaiveDate| {
            in_file
                .get(date)
                .is_none_or(|n| Some(n) >= in_account.get(date))
        };

        let (balances, source) = match known {
            Some((balance, date)) if end_of_day_balances.is_empty() => {
                let changes = self.changes_by_day(account_id, transactions, is_new, whole_day)?;
                (
                    work_out_balances(changes, &in_file, balance, date),
                    "backfill",
                )
            }
            _ => {
                let days = end_of_day_balances.into_iter();
                (days.filter(|(d, _)| whole_day(d)).collect(), "csv_import")
            }
        };
        let (Some(first), Some(last)) = (
            balances.keys().next().copied(),
            balances.keys().next_back().copied(),
        ) else {
            return Ok(BalancePlan::default());
        };

        let (agree, replaced): (Vec<_>, Vec<_>) = existing
            .into_iter()
            .filter(|s| (first..=last).contains(&s.snapshot_time.date()))
            .partition(|s| {
                let date = s.snapshot_time.date();
                // A day without transactions ends like the one before.
                let (_, balance) = balances.range(..=date).next_back().unwrap();
                !whole_day(&date) || same_balance(s.balance, *balance)
            });

        let has_one = |date| agree.iter().any(|s| s.snapshot_time.date() == date);
        let new = balances
            .iter()
            .filter(|(date, _)| !has_one(**date))
            .map(|(&date, &balance)| {
                BalanceSnapshot::new(account_id, balance, end_of_day(date), source)
            })
            .collect();
        Ok(BalancePlan { new, replaced })
    }

    /// What the transactions of each day add up to: what the file says for the
    /// days it has, and what's in the account after it. Days that the file has
    /// only a part of are filled up from other files.
    fn changes_by_day(
        &self,
        account_id: &str,
        transactions: &[Transaction],
        is_new: &[bool],
        whole_day: impl Fn(&NaiveDate) -> bool,
    ) -> Result<BTreeMap<NaiveDate, Decimal>> {
        let mut changes: BTreeMap<NaiveDate, Decimal> = BTreeMap::new();
        for (tx, new) in transactions.iter().zip(is_new) {
            let change = changes.entry(tx.transaction_date).or_default();
            if whole_day(&tx.transaction_date) || *new {
                *change += tx.amount;
            }
        }
        let last = changes.keys().next_back().copied();
        for tx in self.repository.get_transactions_by_account(account_id)? {
            let date = tx.transaction_date;
            if Some(date) > last || (!whole_day(&date) && tx.csv_fingerprint.is_some()) {
                *changes.entry(date).or_default() += tx.amount;
            }
        }
        Ok(changes)
    }

    /// Put everything back to how it was before an import.
    pub fn undo(&self, undo: &UndoImport) -> Result<()> {
        self.repository.undo_import(
            &undo.batch_id,
            &undo.balances_added,
            &undo.balances_replaced,
        )
    }

    /// Save an import profile
    pub fn save_profile(
        &self,
        name: &str,
        mappings: &ColumnMappings,
        options: &ImportOptions,
    ) -> Result<()> {
        let mut config = Config::load(&self.treeline_dir)?;
        config.import_profiles.insert(
            name.to_string(),
            ImportProfile {
                column_mappings: mappings.clone(),
                date_format: None,
                skip_rows: options.skip_rows as usize,
                options: ConfigImportOptions {
                    flip_signs: options.flip_signs,
                    debit_negative: options.debit_negative,
                    skip_rows: options.skip_rows as usize,
                    number_format: match options.number_format {
                        NumberFormat::Us => None, // Default, omit from config
                        _ => Some(options.number_format.to_string()),
                    },
                },
            },
        );
        config.save(&self.treeline_dir)?;
        Ok(())
    }

    /// Get a saved profile
    pub fn get_profile(&self, name: &str) -> Result<Option<ImportProfile>> {
        let config = Config::load(&self.treeline_dir)?;
        Ok(config.import_profiles.get(name).cloned())
    }

    /// Find an account by its id, its name or nickname (in any case), or a part of
    /// those. None if there's no such account. If there are several, that's an error
    /// that lists them.
    pub fn find_account(&self, account: &str) -> Result<Option<String>> {
        let accounts = self.repository.get_accounts()?;
        if accounts.iter().any(|a| a.id == account) {
            return Ok(Some(account.to_string()));
        }
        let query = account.to_lowercase();
        let matching = |is_match: fn(&str, &str) -> bool| -> Vec<_> {
            accounts
                .iter()
                .filter(|a| {
                    let names = [Some(&a.name), a.nickname.as_ref()];
                    let mut names = names.into_iter().flatten();
                    names.any(|name| is_match(&name.to_lowercase(), &query))
                })
                .collect()
        };
        let mut found = matching(|name, query| name == query);
        if found.is_empty() {
            found = matching(|name, query| name.contains(query));
        }
        match found.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some(one.id.clone())),
            several => anyhow::bail!(
                "Multiple accounts match '{}'. Be more specific or use the UUID:\n{}",
                account,
                format_account_list(several)
            ),
        }
    }

    /// Like `find_account`, but it has to be there.
    pub fn resolve_account(&self, account: &str) -> Result<String> {
        if let Some(id) = self.find_account(account)? {
            return Ok(id);
        }
        let accounts = self.repository.get_accounts()?;
        if accounts.is_empty() {
            anyhow::bail!(
                "No accounts found. Create an account first with 'tl sync' or import to a new account."
            );
        }
        anyhow::bail!(
            "No account matching '{}'. Available accounts:\n{}",
            account,
            format_account_list(&accounts.iter().collect::<Vec<_>>())
        );
    }

    /// Get a display name for an account UUID.
    ///
    /// Returns "Name (Nickname)" if a nickname exists, otherwise just "Name".
    /// Falls back to the UUID string if the account is not found.
    pub fn get_account_display_name(&self, account_id: &str) -> String {
        self.repository
            .get_account_by_id(account_id)
            .ok()
            .flatten()
            .map(|a| {
                if let Some(nick) = &a.nickname {
                    format!("{} ({})", a.name, nick)
                } else {
                    a.name.clone()
                }
            })
            .unwrap_or_else(|| account_id.to_string())
    }

    /// Which signs to turn around so that purchases are negative here, as money that's
    /// spent is everywhere else.
    ///
    /// Banks write card purchases either way, so for a card or loan the file has to tell.
    /// In a debit column, whatever the account, an amount without a sign is money out.
    pub fn detect_signs(
        &self,
        file_path: &Path,
        account_id: &str,
        mappings: &ColumnMappings,
        skip_rows: u32,
        number_format: NumberFormat,
    ) -> Result<Signs> {
        let account = self
            .repository
            .get_account_by_id(account_id)?
            .context("Account not found")?;
        let file = CsvFile::read(file_path, skip_rows)?;
        let read = |debit_negative| {
            let options = ImportOptions {
                debit_negative,
                number_format,
                ..Default::default()
            };
            let rows = read_transactions(&file, &account, mappings, &options)?.rows;
            Ok::<Vec<Transaction>, anyhow::Error>(rows.into_iter().map(|(tx, _)| tx).collect())
        };
        // The same row would be there twice if it came in with another sign than before.
        let mut earlier = self.repository.get_transactions_by_account(account_id)?;
        earlier.retain(|tx| tx.csv_fingerprint.is_some());

        let chosen = |column: &Option<String>| column.as_deref().is_some_and(|c| !c.is_empty());
        if chosen(&mappings.debit) || chosen(&mappings.credit) {
            let money_in_only = || earlier.iter().all(|tx| tx.amount > Decimal::ZERO);
            let turned_around = match account.is_liability() {
                true => purchases_are_negative(&earlier) == Some(false),
                false => earlier.len() > 2 && money_in_only(),
            };
            let amounts = |rows: Vec<Transaction>| -> Vec<Decimal> {
                rows.iter().map(|tx| tx.amount).collect()
            };
            return Ok(Signs {
                debit_negative: !turned_around && amounts(read(false)?) != amounts(read(true)?),
                ..Default::default()
            });
        }
        if !account.is_liability() {
            let rows = read(false)?;
            let income = rows.iter().filter(|tx| tx.amount > Decimal::ZERO).count();
            return Ok(Signs {
                // A few rows don't tell.
                nearly_all_income: rows.len() >= 5 && income * 5 >= rows.len() * 4,
                ..Default::default()
            });
        }
        let wanted = purchases_are_negative(&earlier).unwrap_or(true);
        let in_file = purchases_are_negative(&read(false)?);
        Ok(Signs {
            flip_signs: in_file.is_some_and(|negative| negative != wanted),
            ..Default::default()
        })
    }
}

/// Which amounts of a file to turn around
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Signs {
    pub flip_signs: bool,
    pub debit_negative: bool,
    /// Worth asking about: it can be a card in an account that isn't a liability.
    pub nearly_all_income: bool,
}

/// Whether purchases with a card are negative in these transactions. Most rows are
/// purchases; payments and refunds have the other sign. None if it can't be told.
fn purchases_are_negative(transactions: &[Transaction]) -> Option<bool> {
    static MONEY_BACK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(payment|pymt|pmt|autopay|thank you|refund|return|credit|reward|cash ?back)",
        )
        .unwrap()
    });
    let mut votes = 0;
    for tx in transactions.iter().filter(|tx| !tx.amount.is_zero()) {
        let description = tx.description.as_deref().unwrap_or_default();
        let negative = tx.amount < Decimal::ZERO;
        votes += if negative != MONEY_BACK.is_match(description) {
            1
        } else {
            -1
        };
    }
    (votes != 0).then_some(votes > 0)
}

/// What's in a file, in its order
struct FileRows {
    /// Each with the balance after it, if there's a column for that
    rows: Vec<(Transaction, Option<Decimal>)>,
    unreadable: i64,
    first_unreadable: Option<Unreadable>,
}

fn read_transactions(
    file: &CsvFile,
    account: &Account,
    mappings: &ColumnMappings,
    options: &ImportOptions,
) -> Result<FileRows> {
    // A column that was asked for but isn't there is an error. Going on
    // without it would lose half of the amounts, or every description.
    let column = |kind: &str, name: &str| {
        file.headers
            .iter()
            .position(|h| h == name)
            .with_context(|| {
                let there = file.headers.join(", ");
                format!("{kind} column '{name}' not found. The file has: {there}")
            })
    };
    let optional = |kind: &str, name: &Option<String>| {
        name.as_deref()
            .filter(|n| !n.is_empty())
            .map(|n| column(kind, n))
            .transpose()
    };
    let date_idx = column("Date", &mappings.date)?;
    let debit_idx = optional("Debit", &mappings.debit)?;
    let credit_idx = optional("Credit", &mappings.credit)?;
    // Debit/credit columns take the place of an amount column.
    let amount_idx = match (debit_idx, credit_idx) {
        (None, None) => Some(column("Amount", &mappings.amount)?),
        _ => None,
    };
    let desc_idx = optional("Description", &mappings.description)?;
    // Optional balance column for running balance snapshots
    let balance_idx = optional("Balance", &mappings.balance)?;
    let category_idx = optional("Category", &mappings.category)?;

    let date_format = DateFormat::detect(
        file.rows
            .iter()
            .filter_map(|r| r.fields.as_ref()?.get(date_idx)),
        writes_day_first(account, options.number_format, file.delimiter),
    );

    // What's in the file, oldest first
    let mut parsed: Vec<(Transaction, Option<Decimal>)> = Vec::new();
    let mut unreadable = 0i64;
    let mut first_unreadable = None;

    for row in &file.rows {
        let amount_at = |i: usize| {
            let text = row.fields.as_ref()?.get(i)?;
            parse_amount(text, options.number_format)
        };
        // Unlike an empty cell, or the "-" that some banks put there
        let garbled = |i: usize| {
            let text = row.fields.as_ref().and_then(|f| f.get(i));
            text.is_some_and(|t| t.contains(|c: char| c.is_ascii_digit()))
        };
        let date = row
            .fields
            .as_ref()
            .and_then(|f| date_format.parse(f.get(date_idx)?));
        // Preserve sign from CSV, only negate if debit_negative option is set
        let debit = debit_idx.and_then(amount_at).map(|d| match d {
            Amount::Plain(v) if options.debit_negative => Amount::Plain(-v.abs()),
            d => d,
        });
        let credit = credit_idx.and_then(amount_at);
        let amount = match (amount_idx, debit, credit) {
            (Some(i), _, _) => amount_at(i),
            // An amount next to a 0 mustn't be lost because it can't be read
            (None, None, _) if debit_idx.is_some_and(garbled) => None,
            (None, _, None) if credit_idx.is_some_and(garbled) => None,
            // Both present: one of them is normally 0
            (None, Some(d), Some(c)) if d.value().abs() < c.value().abs() => Some(c),
            (None, d, c) => d.or(c),
        };

        let (Some(date), Some(amount)) = (date, amount) else {
            unreadable += 1;
            first_unreadable.get_or_insert(Unreadable {
                line: row.line,
                problem: match (&row.fields, date) {
                    (None, _) => "the columns don't line up with the headers",
                    (_, None) => "the date isn't in a format Treeline knows",
                    _ => "the amount can't be read in this number format",
                },
            });
            continue;
        };

        // Apply flip_signs if requested (for credit card statements)
        let amount = match amount {
            Amount::Plain(v) if options.flip_signs => -v,
            a => a.value(),
        };

        // Get description
        let description = desc_idx
            .and_then(|i| row.fields.as_ref()?.get(i))
            .map(|s| s.to_string());

        // Generate fingerprint for deduplication
        let fingerprint = generate_fingerprint(&account.id, &date, &amount, description.as_deref());

        let mut tx = Transaction::new(&account.id, amount, date);
        tx.description = description;
        // Use dedicated csv_fingerprint column for deduplication
        tx.csv_fingerprint = Some(fingerprint.clone());
        // Tags are lowercase everywhere else too.
        let category = category_idx
            .and_then(|i| row.fields.as_ref()?.get(i))
            .map(|c| c.trim().to_lowercase());
        tx.tags = category
            .filter(|c| !c.is_empty() && c != "uncategorized")
            .into_iter()
            .collect();

        parsed.push((tx, balance_idx.and_then(amount_at).map(Amount::value)));
    }

    Ok(FileRows {
        rows: parsed,
        unreadable,
        first_unreadable,
    })
}

fn same_balance(a: Decimal, b: Decimal) -> bool {
    (a - b).abs() < Decimal::new(1, 2)
}

/// Whether a file's balances have the opposite sign of the ones the account has
/// for the same days, such as what's owed on a card. None if those don't tell.
fn has_opposite_signs<'a>(
    rows: &[(Transaction, Option<Decimal>)],
    existing: impl IntoIterator<Item = &'a BalanceSnapshot>,
) -> Option<bool> {
    let days: BTreeMap<NaiveDate, Decimal> = rows
        .iter()
        .filter_map(|(tx, balance)| Some((tx.transaction_date, (*balance)?)))
        .collect();
    let last = *days.keys().next_back()?;
    let mut votes = 0;
    for snapshot in existing {
        let date = snapshot.snapshot_time.date();
        if let Some((_, &balance)) = days.range(..=date.min(last)).next_back() {
            if date <= last && !balance.is_zero() {
                votes += same_balance(snapshot.balance, -balance) as i32;
                votes -= same_balance(snapshot.balance, balance) as i32;
            }
        }
    }
    (votes != 0).then_some(votes > 0)
}

/// Whether the balances a file has for a credit card or loan are what's owed.
/// Here, debt is negative. The rows are oldest first.
fn shows_debt(rows: &[(Transaction, Option<Decimal>)], existing: &[BalanceSnapshot]) -> bool {
    // Older versions saved debts as positive, so only negative ones are sure.
    let debts = existing.iter().filter(|s| s.balance < Decimal::ZERO);
    has_opposite_signs(rows, debts)
        .or_else(|| goes_up_with_spending(rows))
        .or_else(|| has_opposite_signs(rows, existing))
        .unwrap_or_else(|| {
            // Nothing to go by. A card is more often owed on than overpaid.
            let balances = || rows.iter().filter_map(|(_, balance)| *balance);
            balances().filter(|b| *b > Decimal::ZERO).count() * 2 > balances().count()
        })
}

/// None if the balances don't add up either way, or there's only one.
fn goes_up_with_spending(rows: &[(Transaction, Option<Decimal>)]) -> Option<bool> {
    let mut votes = 0;
    for pair in rows.windows(2) {
        if let [(_, Some(before)), (tx, Some(after))] = pair {
            votes += (after - before == -tx.amount) as i32 - (after - before == tx.amount) as i32;
        }
    }
    (votes != 0).then_some(votes > 0)
}

/// Work backwards from a known balance to what each day since the start of the
/// file ended on.
fn work_out_balances(
    mut changes: BTreeMap<NaiveDate, Decimal>,
    in_file: &HashMap<NaiveDate, usize>,
    known_balance: Decimal,
    known_date: NaiveDate,
) -> BTreeMap<NaiveDate, Decimal> {
    let first = in_file.keys().min().copied().unwrap_or(known_date);
    changes.entry(known_date).or_default();

    let mut balances = BTreeMap::new();
    let mut balance = known_balance;
    for (&date, change) in changes.range(first.min(known_date)..=known_date).rev() {
        balances.insert(date, balance);
        balance -= change;
    }
    balances
}

/// Whether 05/04 most likely means 5 April, if the file itself doesn't tell.
fn writes_day_first(account: &Account, numbers: NumberFormat, delimiter: u8) -> bool {
    numbers != NumberFormat::Us
        || delimiter == b';'
        || !matches!(account.currency.as_str(), "USD" | "CAD" | "")
}

/// Whether a file starts with the newest transaction, as most banks' do. The
/// running balance shows it best, because some only turn the days around.
fn newest_first(rows: &[(Transaction, Option<Decimal>)], is_liability: bool) -> bool {
    let (mut votes, mut signed_votes) = (0, 0);
    for pair in rows.windows(2) {
        if let [(a, Some(before)), (b, Some(after))] = pair {
            let change = after - before;
            votes += (change.abs() == a.amount.abs()) as i32;
            votes -= (change.abs() == b.amount.abs()) as i32;
            signed_votes += (change == -a.amount) as i32 - (change == b.amount) as i32;
        }
    }
    // The same amount every time. Then the sign tells, but not for a debt: that can go
    // up or down with spending.
    if votes == 0 && !is_liability {
        votes = signed_votes;
    }
    match (votes, rows.first(), rows.last()) {
        (0, Some((first, _)), Some((last, _))) => first.transaction_date > last.transaction_date,
        _ => votes > 0,
    }
}

/// Generate a fingerprint for transaction deduplication
/// Based on account_id, date, amount, and normalized description
pub(super) fn generate_fingerprint(
    account_id: &str,
    date: &NaiveDate,
    amount: &Decimal,
    description: Option<&str>,
) -> String {
    let normalized_desc = description
        .map(|d| normalize_description(d))
        .unwrap_or_default();

    let fingerprint_input = format!("{}|{}|{:.2}|{}", account_id, date, amount, normalized_desc);

    let mut hasher = Sha256::new();
    hasher.update(fingerprint_input.as_bytes());
    let result = hasher.finalize();

    // Return first 16 characters of hex hash
    result[..8].iter().map(|b| format!("{:02x}", b)).collect()
}

/// Normalize description for fingerprinting
/// Matches Python implementation exactly:
/// - Lowercase
/// - Remove literal "null" strings (CSV exports)
/// - Remove card number masks (10+ X's followed by 4 digits)
/// - Normalize account/phone numbers to last 4 digits
/// - Remove whitespace and special characters
fn normalize_description(desc: &str) -> String {
    static NULL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bnull\b").unwrap());
    static CARD_MASK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"x{10,}\d{4}").unwrap());
    static ACCOUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[x0-9]{7,12}").unwrap());

    let desc = desc.to_lowercase();
    let desc = NULL.replace_all(&desc, "");
    let desc = CARD_MASK.replace_all(&desc, "");
    let mut desc = ACCOUNT
        .replace_all(&desc, |found: &regex::Captures| {
            let digits: String = found[0].chars().filter(char::is_ascii_digit).collect();
            match digits.len() {
                4.. => digits[digits.len() - 4..].to_string(),
                _ => found[0].to_string(),
            }
        })
        .into_owned();
    desc.retain(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    desc
}

#[derive(Debug, Default, Serialize)]
pub struct ImportResult {
    /// Unique batch ID for this import
    pub batch_id: String,
    /// Total transactions discovered in CSV
    pub discovered: i64,
    /// How many of those weren't there yet
    pub new: i64,
    /// Successfully imported transactions
    pub imported: i64,
    /// Skipped transactions (invalid or duplicate)
    pub skipped: i64,
    /// Rows that couldn't be read. They're part of `skipped`.
    pub unreadable: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_unreadable: Option<Unreadable>,
    /// Number of fingerprints checked for deduplication
    pub fingerprints_checked: i64,
    /// Number of balance snapshots created from running balance column
    pub balance_snapshots_created: i64,
    /// Number of balances that didn't agree with the file
    pub balances_replaced: i64,
    /// Which ones, and what they become
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub balance_changes: Vec<BalanceChange>,
    /// What `undo` needs to put everything back
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undo: Option<UndoImport>,
    /// Whether this was a preview (no changes applied)
    pub preview: bool,
    /// Transaction previews (only in preview mode)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transactions: Option<Vec<TransactionPreview>>,
}

/// A balance that doesn't agree with the file
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BalanceChange {
    pub date: String,
    pub existing: String,
    pub existing_source: Option<String>,
    /// What the day ends on. None when it only gets removed: there are no
    /// transactions that day, so the balance before it still holds.
    pub balance: Option<String>,
}

/// What an import does to the balances of an account
#[derive(Default)]
struct BalancePlan {
    new: Vec<BalanceSnapshot>,
    replaced: Vec<BalanceSnapshot>,
}

impl BalancePlan {
    /// Newest first, like the transactions in a preview
    fn changes(&self) -> Vec<BalanceChange> {
        let mut changes: Vec<BalanceChange> = self
            .replaced
            .iter()
            .map(|old| {
                let date = old.snapshot_time.date();
                let new = self.new.iter().find(|n| n.snapshot_time.date() == date);
                BalanceChange {
                    date: date.to_string(),
                    existing: old.balance.to_string(),
                    existing_source: old.source.clone(),
                    balance: new.map(|n| n.balance.to_string()),
                }
            })
            .collect();
        changes.sort_by(|a, b| b.date.cmp(&a.date));
        changes
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoImport {
    pub batch_id: String,
    pub balances_added: Vec<String>,
    pub balances_replaced: Vec<BalanceSnapshot>,
}

/// Where to look in the file. Never the text itself, which is private.
#[derive(Debug, Clone, Serialize)]
pub struct Unreadable {
    pub line: u64,
    pub problem: &'static str,
}

impl std::fmt::Display for Unreadable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Line {}: {}", self.line, self.problem)
    }
}

#[derive(Debug, Serialize)]
pub struct TransactionPreview {
    pub date: String,
    pub amount: String,
    pub description: Option<String>,
    /// Running balance (from CSV, if mapped)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance: Option<String>,
    /// The bank's category, if that's imported
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// Format a list of accounts for display in error messages.
fn format_account_list(accounts: &[&Account]) -> String {
    accounts
        .iter()
        .map(|a| {
            if let Some(nick) = &a.nickname {
                format!("  {} ({}) — {}", a.name, nick, a.id)
            } else {
                format!("  {} — {}", a.name, a.id)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
