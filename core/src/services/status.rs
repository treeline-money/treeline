//! Status service - account and transaction summaries

use std::sync::Arc;

use anyhow::Result;
use chrono::{NaiveDate, Utc};
use serde::Serialize;

use super::sync::gets_transactions;
use crate::adapters::duckdb::DuckDbRepository;

/// A manual account whose latest balance is older than this is reported in
/// `StatusSummary::stale_manual_balances`.
pub const STALE_MANUAL_BALANCE_DAYS: i64 = 30;

/// Status service for account summaries
pub struct StatusService {
    repository: Arc<DuckDbRepository>,
}

impl StatusService {
    pub fn new(repository: Arc<DuckDbRepository>) -> Self {
        Self { repository }
    }

    /// Get overall status summary
    pub fn get_status(&self) -> Result<StatusSummary> {
        self.get_status_as_of(Utc::now().date_naive())
    }

    /// Status summary with balance ages measured from `today`.
    pub fn get_status_as_of(&self, today: NaiveDate) -> Result<StatusSummary> {
        let accounts = self.repository.get_accounts()?;
        let transaction_count = self.repository.get_transaction_count()?;
        let snapshot_count = self.repository.get_balance_snapshot_count()?;
        let sync_times = self.repository.get_integration_sync_times()?;
        let date_range = self.repository.get_transaction_date_range()?;
        let snapshot_dates = self.repository.get_latest_snapshot_dates()?;
        let mut account_sync_times = self.repository.get_account_sync_times()?;
        let integrations = self.repository.get_integrations()?;

        let accounts: Vec<AccountSummary> = accounts
            .into_iter()
            .map(|a| {
                let id = a.id.to_string();
                let balance_as_of = snapshot_dates.get(&id).copied();
                // It keeps the time from before it was disconnected or set to balances only.
                let still_gets_them = integrations.iter().any(|i| {
                    let ext_id = match i.name.as_str() {
                        "simplefin" => a.sf_id.as_deref(),
                        "lunchflow" => a.lf_id.as_deref(),
                        "demo" => Some(a.name.as_str()),
                        _ => None,
                    };
                    ext_id.is_some_and(|id| gets_transactions(&i.settings, id))
                });
                let transactions_until = account_sync_times.remove(&id);
                AccountSummary {
                    transactions_until: transactions_until.filter(|_| still_gets_them),
                    id,
                    name: a.name,
                    institution_name: a.institution_name,
                    is_manual: a.is_manual,
                    currency: a.currency,
                    balance_as_of: balance_as_of.map(|d| d.format("%Y-%m-%d").to_string()),
                }
            })
            .collect();

        let mut stale_manual_balances: Vec<StaleBalance> = accounts
            .iter()
            .filter(|a| a.is_manual)
            .filter_map(|a| {
                // A manual account with no balance at all is listed too, so
                // "never entered" isn't mistaken for "current".
                let as_of = a
                    .balance_as_of
                    .as_deref()
                    .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
                let days_old = as_of.map(|d| (today - d).num_days());
                let stale = days_old.map_or(true, |d| d > STALE_MANUAL_BALANCE_DAYS);
                stale.then(|| StaleBalance {
                    account_id: a.id.clone(),
                    name: a.name.clone(),
                    balance_as_of: as_of.map(|d| d.format("%Y-%m-%d").to_string()),
                    days_old,
                })
            })
            .collect();
        // Never-entered first, then oldest first.
        stale_manual_balances.sort_by_key(|b| std::cmp::Reverse(b.days_old.unwrap_or(i64::MAX)));

        let empty = accounts.is_empty() && sync_times.is_empty();
        let getting_started = empty.then_some(GETTING_STARTED);

        Ok(StatusSummary {
            total_accounts: accounts.len() as i64,
            total_transactions: transaction_count,
            total_snapshots: snapshot_count,
            total_integrations: sync_times.len() as i64,
            integration_names: sync_times.iter().map(|(name, _)| name.clone()).collect(),
            integrations: sync_times
                .into_iter()
                .map(|(name, last_synced_at)| IntegrationStatus {
                    name,
                    last_synced_at,
                })
                .collect(),
            accounts,
            stale_manual_balances,
            date_range,
            getting_started,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct StatusSummary {
    pub total_accounts: i64,
    pub total_transactions: i64,
    pub total_snapshots: i64,
    pub total_integrations: i64,
    pub integration_names: Vec<String>,
    /// Each integration with when it last finished a clean sync.
    pub integrations: Vec<IntegrationStatus>,
    pub accounts: Vec<AccountSummary>,
    /// Manual accounts with no balance, or whose latest balance is more than
    /// `STALE_MANUAL_BALANCE_DAYS` old. Never-entered first, then oldest first.
    pub stale_manual_balances: Vec<StaleBalance>,
    pub date_range: DateRange,
    /// How to get some data in, as long as there's none
    #[serde(skip_serializing_if = "Option::is_none")]
    pub getting_started: Option<&'static str>,
}

const GETTING_STARTED: &str = "\
There's no data in Treeline yet. On the computer it runs on, there are three ways to get started:
- Import a CSV file from a bank: tl import <file> --account \"Checking\" --create-if-not-exists
  (for a credit card, add --account-type credit)
- Sync banks through SimpleFIN or Lunch Flow: tl setup
- Look around with sample data: tl demo on";

#[derive(Debug, Serialize)]
pub struct IntegrationStatus {
    pub name: String,
    /// When the last clean sync finished (UTC, RFC 3339): transactions fetched,
    /// no errors, no provider warnings. None until the first one after upgrading.
    pub last_synced_at: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AccountSummary {
    pub id: String,
    pub name: String,
    pub institution_name: Option<String>,
    pub is_manual: bool,
    /// Accounts can have different ones, and those can't be added together.
    pub currency: String,
    /// Date of the latest balance snapshot (YYYY-MM-DD), if any.
    pub balance_as_of: Option<String>,
    /// Up to when this account has all of its bank's transactions (UTC, RFC 3339).
    /// None if it doesn't get any from a bank, and until the first clean sync.
    pub transactions_until: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct StaleBalance {
    pub account_id: String,
    pub name: String,
    /// None if no balance was ever entered.
    pub balance_as_of: Option<String>,
    pub days_old: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct DateRange {
    pub earliest: Option<String>,
    pub latest: Option<String>,
}
