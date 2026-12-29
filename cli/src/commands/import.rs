//! Import command - import transactions from CSV files

use std::io::{self, Read as IoRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use colored::Colorize;
use comfy_table::{ContentArrangement, Table};
use rust_decimal::Decimal;
use tempfile::NamedTempFile;
use treeline_core::config::{ColumnMappings, Config};
use treeline_core::services::import::{ImportOptions, ImportResult, NumberFormat, Signs};
use treeline_core::services::{AccountFields, AccountService, CsvLayout};

use super::{get_context, get_treeline_dir};

pub fn run(
    file: &str,
    account: &str,
    date_column: Option<&str>,
    amount_column: Option<&str>,
    description_column: Option<&str>,
    debit_column: Option<&str>,
    credit_column: Option<&str>,
    balance_column: Option<&str>,
    category_column: Option<&str>,
    flip_signs: Option<bool>,
    debit_negative: Option<bool>,
    skip_rows: Option<u32>,
    number_format: Option<&str>,
    anchor_balance: Option<f64>,
    anchor_date: Option<&str>,
    keep_balances: bool,
    create_if_not_exists: bool,
    account_type: Option<&str>,
    currency: Option<&str>,
    profile: Option<&str>,
    save_profile: Option<&str>,
    dry_run: bool,
    json: bool,
) -> Result<()> {
    let ctx = get_context()?;

    // Resolve file path — support stdin via "-"
    let source = resolve_file(file)?;
    let file_path = source.path();

    // Load profile if specified
    let loaded_profile = if let Some(profile_name) = profile {
        let p = ctx
            .import_service
            .get_profile(profile_name)?
            .with_context(|| format!("Import profile '{}' not found", profile_name))?;
        Some(p)
    } else {
        None
    };

    // Build column mappings with resolution order:
    // 1. Explicit flags (highest priority)
    // 2. Profile settings
    // 3. Auto-detection (fallback)
    let known_skip_rows = skip_rows.filter(|rows| *rows > 0 || loaded_profile.is_none());
    let layout = CsvLayout::read(
        file_path,
        known_skip_rows.or(loaded_profile
            .as_ref()
            .map(|p| p.skip_rows.max(p.options.skip_rows) as u32)),
    )?;
    let mut detected = layout.columns;

    let profile_mappings = loaded_profile.as_ref().map(|p| &p.column_mappings);
    // Debit and credit columns win over an amount column, so they mustn't be
    // guessed when someone has already said where the amounts are.
    if amount_column.is_some() || profile_mappings.is_some() {
        detected.debit = None;
        detected.credit = None;
    }
    let names_amount_only =
        amount_column.is_some() && debit_column.is_none() && credit_column.is_none();
    let profile_split = profile_mappings.filter(|_| !names_amount_only);

    let mappings = ColumnMappings {
        date: date_column
            .map(String::from)
            .or_else(|| profile_mappings.map(|m| m.date.clone()))
            .or(detected.date)
            .unwrap_or_else(|| "Date".to_string()),
        amount: amount_column
            .map(String::from)
            .or_else(|| profile_mappings.map(|m| m.amount.clone()))
            .or(detected.amount)
            .unwrap_or_else(|| "Amount".to_string()),
        description: resolve_optional_column(
            description_column,
            profile_mappings.and_then(|m| m.description.as_deref()),
            detected.description.as_deref(),
        ),
        debit: resolve_optional_column(
            debit_column,
            profile_split.and_then(|m| m.debit.as_deref()),
            detected.debit.as_deref(),
        ),
        credit: resolve_optional_column(
            credit_column,
            profile_split.and_then(|m| m.credit.as_deref()),
            detected.credit.as_deref(),
        ),
        balance: balance_column
            .map(String::from)
            .or_else(|| profile_mappings.and_then(|m| m.balance.clone())),
        category: category_column
            .map(String::from)
            .or_else(|| profile_mappings.and_then(|m| m.category.clone())),
    };

    // Build import options with same resolution order
    let profile_opts = loaded_profile.as_ref().map(|p| &p.options);
    // Parse anchor balance/date
    let parsed_anchor_balance = anchor_balance.and_then(|b| b.to_string().parse::<Decimal>().ok());
    let parsed_anchor_date = anchor_date
        .map(|d| {
            chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d")
                .with_context(|| format!("Invalid anchor date '{}', expected YYYY-MM-DD", d))
        })
        .transpose()?;

    let mut options = ImportOptions {
        flip_signs: flip_signs.unwrap_or(profile_opts.is_some_and(|o| o.flip_signs)),
        debit_negative: debit_negative.unwrap_or(profile_opts.is_some_and(|o| o.debit_negative)),
        skip_rows: layout.skip_rows,
        number_format: match (number_format, profile_opts) {
            (Some(format), _) => NumberFormat::from_str(format),
            (None, Some(o)) => NumberFormat::from_str(o.number_format.as_deref().unwrap_or("us")),
            (None, None) => layout.number_format,
        },
        anchor_balance: parsed_anchor_balance,
        anchor_date: parsed_anchor_date,
        keep_balances,
    };

    // Resolve account by UUID or name, creating if --create-if-not-exists
    let found = match create_if_not_exists {
        true => ctx.import_service.find_account(account)?,
        false => Some(ctx.import_service.resolve_account(account)?),
    };
    let created = found.is_none();
    let account_id = match found {
        Some(id) => id,
        None => AccountService::new(ctx.repository.clone()).create(
            AccountFields::new(account, account_type),
            currency.unwrap_or(&Config::load(&get_treeline_dir())?.currency),
            None,
        )?,
    };

    // Run import (preview or execute)
    let detect_signs = flip_signs.is_none() && debit_negative.is_none() && profile_opts.is_none();
    let mut signs = Signs::default();
    let mut import = || {
        if detect_signs {
            signs = ctx.import_service.detect_signs(
                file_path,
                &account_id,
                &mappings,
                options.skip_rows,
                options.number_format,
            )?;
            options.flip_signs = signs.flip_signs;
            options.debit_negative = signs.debit_negative;
        }
        ctx.import_service
            .import(file_path, &account_id, &mappings, &options, dry_run)
    };
    let result = import();
    // Resolve account name for display (via service layer)
    let account_display = ctx.import_service.get_account_display_name(&account_id);
    if created && (dry_run || result.is_err()) {
        ctx.repository.delete_account(&account_id)?;
    } else if created && !json {
        println!("{} account '{}'", "Created".green(), account);
    }
    let result = result?;
    if signs.flip_signs {
        eprintln!("Turned the signs around: the file shows purchases as positive. (--flip-signs=false leaves them)");
    }
    if signs.debit_negative {
        eprintln!(
            "Debits are money out, so they're negative here. (--debit-negative=false leaves them)"
        );
    }

    if signs.nearly_all_income {
        eprintln!("Nearly all of these count as income. If they're purchases with a card, import them with --flip-signs, or into an account with --account-type credit.");
    }

    // Save profile if requested (only on successful non-preview import)
    if let Some(profile_name) = save_profile {
        if !dry_run {
            ctx.import_service
                .save_profile(profile_name, &mappings, &options)?;
            if !json {
                println!(
                    "{}",
                    format!("Saved import profile '{}'", profile_name).green()
                );
            }
        }
    }

    // Output
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }

    if dry_run {
        println!(
            "{} {} → {}",
            "Preview".yellow(),
            file_path.display(),
            account_display.bold()
        );
        println!();

        // Show preview table
        if let Some(transactions) = &result.transactions {
            if transactions.is_empty() {
                println!("  No transactions found in CSV.");
            } else {
                let mut table = Table::new();
                table.set_content_arrangement(ContentArrangement::Dynamic);

                let has_balance = transactions.iter().any(|t| t.balance.is_some());
                if has_balance {
                    table.set_header(vec!["Date", "Amount", "Description", "Balance"]);
                } else {
                    table.set_header(vec!["Date", "Amount", "Description"]);
                }

                for tx in transactions {
                    let desc = tx.description.as_deref().unwrap_or("");
                    if has_balance {
                        table.add_row(vec![
                            &tx.date,
                            &tx.amount,
                            desc,
                            tx.balance.as_deref().unwrap_or(""),
                        ]);
                    } else {
                        table.add_row(vec![&tx.date, &tx.amount, desc]);
                    }
                }

                println!("{}", table);
            }
        }

        println!();
        println!(
            "  Discovered: {} transactions | Couldn't read: {} rows",
            result.discovered, result.unreadable
        );
        print_first_unreadable(&result);
        if !result.balance_changes.is_empty() {
            println!();
            println!(
                "  Balances that don't agree with the file{}:",
                if keep_balances {
                    " (they stay)"
                } else {
                    ", and what they become"
                }
            );
            for change in &result.balance_changes {
                println!(
                    "    {}  {} ({}) → {}",
                    change.date,
                    change.existing,
                    change.existing_source.as_deref().unwrap_or("no source"),
                    change.balance.as_deref().unwrap_or("removed")
                );
            }
        }
        println!();
        println!("{}", "  Dry run — no changes applied.".yellow());
    } else {
        println!(
            "{} {} → {}",
            "Imported".green(),
            file_path.display(),
            account_display.bold()
        );
        println!();
        println!("  Discovered:  {} transactions", result.discovered);
        println!(
            "  Skipped:     {} already imported",
            result.skipped - result.unreadable
        );
        println!("  Imported:    {} transactions", result.imported);
        if result.unreadable > 0 {
            println!("  Couldn't read: {} rows", result.unreadable);
            print_first_unreadable(&result);
        }
        if result.balance_snapshots_created > 0 {
            println!(
                "  Snapshots:   {} balance snapshots",
                result.balance_snapshots_created
            );
        }
        if result.balances_replaced > 0 {
            println!(
                "  Replaced:    {} balances that didn't agree with the file",
                result.balances_replaced
            );
        }
        println!();
        println!("  Batch: {}", result.batch_id);
    }

    Ok(())
}

fn print_first_unreadable(result: &ImportResult) {
    if let Some(first) = &result.first_unreadable {
        println!("  {}", first.to_string().yellow());
    }
}

enum Source {
    File(PathBuf),
    /// Deleted again when the import is done
    Stdin(NamedTempFile),
}

impl Source {
    fn path(&self) -> &Path {
        match self {
            Source::File(path) => path,
            Source::Stdin(file) => file.path(),
        }
    }
}

/// Resolve file path, handling stdin ("-") by writing to a temp file.
fn resolve_file(file: &str) -> Result<Source> {
    if file == "-" {
        // Read from stdin to temp file (ImportService needs a file path)
        let mut buffer = Vec::new();
        io::stdin()
            .read_to_end(&mut buffer)
            .context("Failed to read CSV from stdin")?;

        if buffer.trim_ascii().is_empty() {
            anyhow::bail!("No CSV data received from stdin");
        }

        // Only this user can read it: it's a bank statement.
        let mut temp = NamedTempFile::new().context("Failed to write stdin to temp file")?;
        temp.write_all(&buffer)
            .context("Failed to write stdin to temp file")?;
        Ok(Source::Stdin(temp))
    } else {
        let path = Path::new(file);
        if !path.exists() {
            anyhow::bail!("File not found: {}", file);
        }
        Ok(Source::File(path.to_path_buf()))
    }
}

/// Resolve optional column with flag > profile > detected priority.
fn resolve_optional_column(
    flag: Option<&str>,
    profile: Option<&str>,
    detected: Option<&str>,
) -> Option<String> {
    flag.map(String::from)
        .or_else(|| profile.map(String::from))
        .or_else(|| detected.map(String::from))
}
