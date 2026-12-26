//! Balance service - balance snapshot management

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use chrono::{NaiveDate, NaiveDateTime, NaiveTime, Utc};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::adapters::duckdb::DuckDbRepository;
use crate::domain::{Account, BalanceSnapshot, Transaction};

/// Balance service for balance snapshot management
pub struct BalanceService {
    repository: Arc<DuckDbRepository>,
}

impl BalanceService {
    pub fn new(repository: Arc<DuckDbRepository>) -> Self {
        Self { repository }
    }

    /// Save what an account had at the end of a day, as typed in by its owner.
    pub fn add(&self, account_id: &str, typed: Decimal, day: NaiveDate) -> Result<()> {
        let account = self.account(account_id)?;
        self.repository
            .add_balance_snapshot(&typed_snapshot(&account, typed, day))
    }

    pub fn delete(&self, snapshot_id: &str) -> Result<()> {
        self.repository.delete_balance_snapshot(snapshot_id)
    }

    /// What `backfill_execute` would do, the newest day first.
    pub fn backfill_preview(
        &self,
        account_id: &str,
        known_balance: Decimal,
        known_date: NaiveDate,
        start_date: Option<NaiveDate>,
        end_date: Option<NaiveDate>,
    ) -> Result<Vec<BalanceSnapshotPreview>> {
        let number = |amount: Decimal| amount.to_f64().unwrap_or(0.0);
        let account = self.account(account_id)?;
        let days = self.recalculate(&account, known_balance, known_date, start_date, end_date)?;
        Ok(days
            .into_iter()
            .map(|(date, day)| BalanceSnapshotPreview {
                date: date.to_string(),
                balance: number(day.balance),
                daily_change: number(day.change()),
                transactions: day
                    .transactions
                    .iter()
                    .map(|tx| TransactionSummary {
                        description: tx.description.clone().unwrap_or_default(),
                        amount: number(tx.amount),
                    })
                    .collect(),
                is_new: day.existing.is_none(),
                existing_balance: day.existing.as_ref().map(|s| number(s.balance)),
                existing_source: day.existing.and_then(|s| s.source),
            })
            .collect())
    }

    /// Work out an account's balances from its transactions and one balance that's
    /// known, and replace those it has.
    ///
    /// - known_balance: what the account had at the end of known_date
    /// - start_date, end_date: only replace the days from and up to these. Without
    ///   them, that's all days up to known_date
    pub fn backfill_execute(
        &self,
        account_id: &str,
        known_balance: Decimal,
        known_date: NaiveDate,
        start_date: Option<NaiveDate>,
        end_date: Option<NaiveDate>,
    ) -> Result<BackfillExecuteResult> {
        let account = self.account(account_id)?;
        let days = self.recalculate(&account, known_balance, known_date, start_date, end_date)?;
        let balances: Vec<BalanceSnapshot> = days
            .iter()
            .map(|(date, day)| BalanceSnapshot {
                id: Uuid::new_v4(),
                account_id: account.id,
                balance: day.balance,
                snapshot_time: end_of_day(*date),
                source: Some("backfill".to_string()),
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .collect();
        let replaced = match (days.last(), days.first()) {
            (Some((first, _)), Some((last, _))) => self
                .repository
                .replace_balances_between(account_id, *first, *last, &balances)?,
            _ => 0,
        };
        Ok(BackfillExecuteResult {
            snapshots_created: balances.len() as i64,
            snapshots_updated: replaced as i64, // "updated" means replaced
            snapshots_skipped: 0,
        })
    }

    fn account(&self, account_id: &str) -> Result<Account> {
        self.repository
            .get_account_by_id(account_id)?
            .ok_or_else(|| anyhow::anyhow!("Account not found: {}", account_id))
    }

    /// The days that have transactions or a balance, the newest first, with what
    /// the account had at the end of each.
    fn recalculate(
        &self,
        account: &Account,
        known_balance: Decimal,
        known_date: NaiveDate,
        start_date: Option<NaiveDate>,
        end_date: Option<NaiveDate>,
    ) -> Result<Vec<(NaiveDate, Day)>> {
        let account_id = account.id.to_string();
        let mut days: BTreeMap<NaiveDate, Day> = BTreeMap::new();
        for tx in self.repository.get_transactions_by_account(&account_id)? {
            let day = days.entry(tx.transaction_date).or_default();
            day.transactions.push(tx);
        }
        // The newest comes first, so this keeps what a day ended on.
        for snapshot in self.repository.get_balance_snapshots(Some(&account_id))? {
            let day = days.entry(snapshot.snapshot_time.date()).or_default();
            day.existing.get_or_insert(snapshot);
        }

        let mut balance = account.stored_balance(known_balance);
        let mut result = Vec::new();
        for (date, mut day) in days.into_iter().rev().filter(|(d, _)| *d <= known_date) {
            day.balance = balance;
            balance -= day.change();
            if start_date.is_none_or(|s| date >= s) && end_date.is_none_or(|e| date <= e) {
                result.push((date, day));
            }
        }
        Ok(result)
    }
}

#[derive(Default)]
struct Day {
    /// What the account had at the end of it
    balance: Decimal,
    transactions: Vec<Transaction>,
    existing: Option<BalanceSnapshot>,
}

impl Day {
    fn change(&self) -> Decimal {
        self.transactions.iter().map(|tx| tx.amount).sum()
    }
}

/// A balance someone typed in for the end of a day.
pub(crate) fn typed_snapshot(account: &Account, typed: Decimal, day: NaiveDate) -> BalanceSnapshot {
    let now = Utc::now();
    BalanceSnapshot {
        id: Uuid::new_v4(),
        account_id: account.id,
        balance: account.stored_balance(typed),
        snapshot_time: day.and_hms_opt(23, 59, 59).unwrap(),
        source: Some("manual".to_string()),
        created_at: now,
        updated_at: now,
    }
}

pub(crate) fn end_of_day(date: NaiveDate) -> NaiveDateTime {
    date.and_time(NaiveTime::from_hms_micro_opt(23, 59, 59, 999999).unwrap())
}

/// Summary of a transaction for preview display
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionSummary {
    pub description: String,
    pub amount: f64,
}

/// Preview of a single balance snapshot for UI display
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceSnapshotPreview {
    pub date: String,
    /// The calculated balance for this date (end of day)
    pub balance: f64,
    /// Net transaction amount for this day (positive = inflow, negative = outflow), 0 if no transactions
    pub daily_change: f64,
    /// Transactions that occurred on this day
    pub transactions: Vec<TransactionSummary>,
    /// True if no existing snapshot exists (will be created)
    pub is_new: bool,
    /// The existing balance if one exists (will be replaced)
    pub existing_balance: Option<f64>,
    /// Source of existing snapshot: "sync", "manual", "backfill", "import", or null
    pub existing_source: Option<String>,
}

/// Result of executing balance backfill
#[derive(Debug, Serialize)]
pub struct BackfillExecuteResult {
    pub snapshots_created: i64,
    pub snapshots_updated: i64,
    pub snapshots_skipped: i64,
}
