//! Data aggregation provider port
//!
//! Defines the interface for fetching account and transaction data from
//! external sources (SimpleFIN, demo data, CSV files, etc.)

use std::collections::HashSet;

use chrono::NaiveDate;
use serde::Serialize;
use serde_json::Value as JsonValue;

use crate::domain::result::Result;
use crate::domain::{Account, BalanceSnapshot, HoldingsSnapshot, Transaction};

/// What the user (or an agent) can do about a provider problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    /// A bank login at the provider needs the user to sign in again there
    /// (SimpleFIN Bridge or the Lunch Flow dashboard).
    Reconnect,
    /// The provider rejected Treeline's own access token or API key; set the
    /// integration up again.
    Credentials,
    /// The provider subscription needs payment.
    Payment,
    /// Temporary: the provider or bank failed this time; try again later.
    RetryLater,
    /// Anything else; the message says what happened.
    Other,
}

/// A provider problem that left some data unfetched, in a form agents can act
/// on. Every provider warning has one.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderIssue {
    pub kind: IssueKind,
    /// The provider's own code, e.g. "con.auth", "http.503", "status.DISCONNECTED".
    pub code: Option<String>,
    pub message: String,
    /// Provider account ID, when the problem is specific to one account.
    pub provider_account_id: Option<String>,
    /// Bank or connection name, when the provider says which.
    pub connection: Option<String>,
}

impl ProviderIssue {
    /// An issue from a failed provider request: typed failures keep their
    /// kind, anything else is Other.
    pub fn from_error(
        error: &anyhow::Error,
        message: String,
        provider_account_id: Option<String>,
    ) -> Self {
        let failure = error.downcast_ref::<RequestFailure>().or_else(|| {
            match error.downcast_ref::<crate::domain::result::Error>() {
                Some(crate::domain::result::Error::Provider(f)) => Some(f),
                _ => None,
            }
        });
        let (kind, code) = match failure {
            Some(f) => (f.kind, f.code.clone()),
            None => (IssueKind::Other, None),
        };
        Self {
            kind,
            code,
            message,
            provider_account_id,
            connection: None,
        }
    }
}

/// A failed HTTP request to a provider, with what can be done about it.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct RequestFailure {
    pub kind: IssueKind,
    pub code: Option<String>,
    pub message: String,
}

impl RequestFailure {
    /// Kind for an HTTP status from a provider API.
    pub fn kind_for_status(status: u16) -> IssueKind {
        match status {
            401 | 403 => IssueKind::Credentials,
            402 => IssueKind::Payment,
            408 | 429 | 500..=599 => IssueKind::RetryLater,
            _ => IssueKind::Other,
        }
    }

    pub fn http(status: u16, message: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self {
            kind: Self::kind_for_status(status),
            code: Some(format!("http.{}", status)),
            message: message.into(),
        })
    }

    /// Network failures (timeouts, connection errors) are temporary.
    pub fn network(code: &str, message: impl Into<String>) -> anyhow::Error {
        anyhow::Error::new(Self {
            kind: IssueKind::RetryLater,
            code: Some(format!("network.{}", code)),
            message: message.into(),
        })
    }
}

/// Result of fetching accounts from a provider
#[derive(Debug, Default)]
pub struct FetchAccountsResult {
    pub accounts: Vec<Account>,
    pub balance_snapshots: Vec<BalanceSnapshot>,
    pub warnings: Vec<String>,
    /// Structured form of `warnings`
    pub issues: Vec<ProviderIssue>,
    /// Provider account IDs that something can be missing for
    pub incomplete: HashSet<String>,
}

/// Result of fetching transactions from a provider
#[derive(Debug, Default)]
pub struct FetchTransactionsResult {
    /// Transactions keyed by provider account ID
    pub transactions: Vec<(String, Transaction)>,
    pub warnings: Vec<String>,
    /// Structured form of `warnings`
    pub issues: Vec<ProviderIssue>,
    /// Provider account IDs that something can be missing for
    pub incomplete: HashSet<String>,
}

/// Result of fetching investment holdings from a provider
#[derive(Debug, Default)]
pub struct FetchHoldingsResult {
    /// One snapshot per account the provider reported holdings for.
    /// Accounts the provider can't report holdings for are left out.
    pub snapshots: Vec<HoldingsSnapshot>,
    pub warnings: Vec<String>,
}

/// Data aggregation provider trait
///
/// Implementations fetch account and transaction data from external sources.
/// The SyncService uses this trait to sync data without knowing the specifics
/// of each provider (SimpleFIN, demo, etc.)
pub trait DataAggregationProvider: Send + Sync {
    /// Provider name (e.g., "simplefin", "demo")
    fn name(&self) -> &str;

    /// Whether this provider can fetch accounts
    fn can_get_accounts(&self) -> bool;

    /// Whether this provider can fetch transactions
    fn can_get_transactions(&self) -> bool;

    /// Whether this provider can fetch balance snapshots
    fn can_get_balances(&self) -> bool;

    /// Fetch accounts from the provider
    ///
    /// # Arguments
    /// * `settings` - Provider-specific settings (e.g., access tokens)
    fn get_accounts(&self, settings: &JsonValue) -> Result<FetchAccountsResult>;

    /// Fetch transactions from the provider
    ///
    /// # Arguments
    /// * `start_date` - Start of date range
    /// * `end_date` - End of date range
    /// * `account_ids` - Provider-specific account IDs to fetch (empty = all)
    /// * `settings` - Provider-specific settings
    fn get_transactions(
        &self,
        start_date: NaiveDate,
        end_date: NaiveDate,
        account_ids: &[String],
        settings: &JsonValue,
    ) -> Result<FetchTransactionsResult>;

    /// Fetch current investment holdings for the given provider account IDs.
    /// Providers without holdings support return nothing.
    fn get_holdings(
        &self,
        _account_ids: &[String],
        _settings: &JsonValue,
    ) -> Result<FetchHoldingsResult> {
        Ok(FetchHoldingsResult::default())
    }
}

/// Integration provider trait
///
/// Implementations handle setting up integrations (e.g., claiming SimpleFIN tokens,
/// enabling demo mode).
pub trait IntegrationProvider: Send + Sync {
    /// Set up a new integration
    ///
    /// # Arguments
    /// * `options` - Provider-specific setup options (e.g., setup token for SimpleFIN)
    ///
    /// # Returns
    /// Settings to store for this integration
    fn setup(&self, options: &JsonValue) -> Result<JsonValue>;
}
