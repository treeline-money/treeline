//! Importing a file without being told more than which account it's from. `tl import` and
//! AIs do it this way: what they don't say is worked out, or comes from a saved profile.

use std::path::Path;

use anyhow::Result;
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;

use super::{AccountFields, AccountService, CsvLayout, ImportOptions, ImportResult, ImportService};
use super::{NumberFormat, Signs};
use crate::config::{ColumnMappings, Config, ImportProfile};

/// Which account a file is from
#[derive(Debug, Default)]
pub struct IntoAccount<'a> {
    /// Its id, name, or a part of the name
    pub account: &'a str,
    /// Make a new one if there's no such account
    pub create: bool,
    /// Such as "credit", for a new one
    pub kind: Option<&'a str>,
    /// Of a new one. The one from Settings if it's None
    pub currency: Option<&'a str>,
}

/// How to read a file, as far as somebody has said
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct HowToRead {
    pub date_column: Option<String>,
    pub amount_column: Option<String>,
    pub description_column: Option<String>,
    pub debit_column: Option<String>,
    pub credit_column: Option<String>,
    pub balance_column: Option<String>,
    pub category_column: Option<String>,
    pub flip_signs: Option<bool>,
    pub debit_negative: Option<bool>,
    pub skip_rows: Option<u32>,
    pub number_format: Option<String>,
    pub anchor_balance: Option<Decimal>,
    pub anchor_date: Option<NaiveDate>,
    pub keep_balances: bool,
}

/// What came of it, and how the file was read
#[derive(Debug)]
pub struct Imported {
    pub result: ImportResult,
    pub account_name: String,
    /// It wasn't there before. After a preview it's gone again.
    pub account_created: bool,
    pub mappings: ColumnMappings,
    pub options: ImportOptions,
    /// What was worked out about them, and not said
    pub signs: Signs,
    /// Columns that weren't used, but could be
    pub unused_balance: Option<String>,
    pub unused_category: Option<String>,
}

impl ImportService {
    pub fn import_file(
        &self,
        file: &Path,
        into: &IntoAccount,
        how: &HowToRead,
        profile: Option<&ImportProfile>,
        preview_only: bool,
    ) -> Result<Imported> {
        let profile_options = profile.map(|p| &p.options);
        let skip_rows = how
            .skip_rows
            .filter(|rows| *rows > 0 || profile.is_none())
            .or(profile.map(|p| p.skip_rows.max(p.options.skip_rows) as u32));
        let layout = CsvLayout::read(file, skip_rows)?;

        let options = ImportOptions {
            flip_signs: how
                .flip_signs
                .unwrap_or(profile_options.is_some_and(|o| o.flip_signs)),
            debit_negative: how
                .debit_negative
                .unwrap_or(profile_options.is_some_and(|o| o.debit_negative)),
            skip_rows: layout.skip_rows,
            number_format: match (&how.number_format, profile_options) {
                (Some(format), _) => NumberFormat::from_str(format),
                (None, Some(o)) => {
                    NumberFormat::from_str(o.number_format.as_deref().unwrap_or("us"))
                }
                (None, None) => layout.number_format,
            },
            anchor_balance: how.anchor_balance,
            anchor_date: how.anchor_date,
            keep_balances: how.keep_balances,
        };
        let detected = (
            layout.columns.balance.clone(),
            layout.columns.category.clone(),
        );
        let mappings = mappings(layout, how, profile);

        let accounts = AccountService::new(self.repository().clone());
        let found = match into.create {
            true => self.find_account(into.account)?,
            false => Some(self.resolve_account(into.account)?),
        };
        let account_created = found.is_none();
        let account_id = match found {
            Some(id) => id,
            None => accounts.create(
                AccountFields::new(into.account, into.kind),
                into.currency
                    .unwrap_or(&Config::load(self.treeline_dir())?.currency),
                None,
            )?,
        };
        let account_name = self.get_account_display_name(&account_id);

        let work_out_signs =
            how.flip_signs.is_none() && how.debit_negative.is_none() && profile.is_none();
        let mut imported = Imported {
            result: ImportResult::default(),
            account_name,
            account_created,
            unused_balance: detected.0.filter(|_| mappings.balance.is_none()),
            unused_category: detected.1.filter(|_| mappings.category.is_none()),
            mappings,
            options,
            signs: Signs::default(),
        };
        let done = self.read_and_import(
            file,
            &account_id,
            &mut imported,
            work_out_signs,
            preview_only,
        );
        if account_created && (preview_only || done.is_err()) {
            self.repository().delete_account(&account_id)?;
        }
        done.map(|_| imported)
    }

    fn read_and_import(
        &self,
        file: &Path,
        account_id: &str,
        imported: &mut Imported,
        work_out_signs: bool,
        preview_only: bool,
    ) -> Result<()> {
        let Imported {
            mappings, options, ..
        } = imported;
        if work_out_signs {
            let (rows, format) = (options.skip_rows, options.number_format);
            let signs = self.detect_signs(file, account_id, mappings, rows, format)?;
            options.flip_signs = signs.flip_signs;
            options.debit_negative = signs.debit_negative;
            imported.signs = signs;
        }
        imported.result = self.import(file, account_id, mappings, options, preview_only)?;
        Ok(())
    }
}

/// What was said comes first, then the profile, then what the file tells.
fn mappings(layout: CsvLayout, how: &HowToRead, profile: Option<&ImportProfile>) -> ColumnMappings {
    let mut found = layout.columns;
    let saved = profile.map(|p| &p.column_mappings);
    // Debit and credit columns win over an amount column, so they mustn't be guessed when
    // somebody has already said where the amounts are.
    if how.amount_column.is_some() || saved.is_some() {
        found.debit = None;
        found.credit = None;
    }
    let only_amount =
        how.amount_column.is_some() && how.debit_column.is_none() && how.credit_column.is_none();
    let saved_split = saved.filter(|_| !only_amount);

    let first = |said: &Option<String>, saved: Option<String>, found: Option<String>| {
        said.clone().or(saved).or(found)
    };
    ColumnMappings {
        date: first(&how.date_column, saved.map(|m| m.date.clone()), found.date)
            .unwrap_or_else(|| "Date".to_string()),
        amount: first(
            &how.amount_column,
            saved.map(|m| m.amount.clone()),
            found.amount,
        )
        .unwrap_or_else(|| "Amount".to_string()),
        description: first(
            &how.description_column,
            saved.and_then(|m| m.description.clone()),
            found.description,
        ),
        debit: first(
            &how.debit_column,
            saved_split.and_then(|m| m.debit.clone()),
            found.debit,
        ),
        credit: first(
            &how.credit_column,
            saved_split.and_then(|m| m.credit.clone()),
            found.credit,
        ),
        // These change more than the transactions, so they have to be asked for.
        balance: first(
            &how.balance_column,
            saved.and_then(|m| m.balance.clone()),
            None,
        ),
        category: first(
            &how.category_column,
            saved.and_then(|m| m.category.clone()),
            None,
        ),
    }
}
