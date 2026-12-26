//! Transaction domain model

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use uuid::Uuid;

/// A single financial transaction belonging to an account
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transaction {
    pub id: String,
    pub account_id: String,
    pub amount: Decimal,
    pub description: Option<String>,
    /// Free-form user-editable annotation
    pub notes: Option<String>,
    pub transaction_date: NaiveDate,
    pub posted_date: NaiveDate,
    /// Tags for categorization
    pub tags: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Soft delete timestamp
    pub deleted_at: Option<DateTime<Utc>>,
    /// Parent transaction ID for splits
    pub parent_transaction_id: Option<String>,

    // =========================================================================
    // CSV Import tracking
    // =========================================================================
    /// Hash for CSV re-import protection
    pub csv_fingerprint: Option<String>,
    /// Which import batch this transaction belongs to
    pub csv_batch_id: Option<String>,

    // =========================================================================
    // Manual flag
    // =========================================================================
    /// True if this transaction was manually created by the user
    pub is_manual: bool,

    // =========================================================================
    // Auto-tag tracking
    // =========================================================================
    /// True if any tags on this transaction were applied by auto-tag rules
    pub tags_auto_applied: bool,

    // =========================================================================
    // SimpleFIN: ALL fields from API (https://www.simplefin.org/protocol.html)
    // =========================================================================
    /// SimpleFIN transaction ID (required for dedup)
    pub sf_id: Option<String>,
    /// UNIX timestamp when posted (required)
    pub sf_posted: Option<i64>,
    /// Raw amount string (required)
    pub sf_amount: Option<String>,
    /// Raw description (required)
    pub sf_description: Option<String>,
    /// UNIX timestamp of actual transaction (optional)
    pub sf_transacted_at: Option<i64>,
    /// Is transaction pending (optional)
    pub sf_pending: Option<bool>,
    /// Extra blob pass-through (optional)
    pub sf_extra: Option<JsonValue>,

    // =========================================================================
    // Lunchflow: ALL fields from API
    // =========================================================================
    /// Lunchflow transaction ID (required for dedup)
    pub lf_id: Option<String>,
    /// Lunchflow account ID
    pub lf_account_id: Option<String>,
    /// Raw amount
    pub lf_amount: Option<Decimal>,
    /// Currency code
    pub lf_currency: Option<String>,
    /// Transaction date
    pub lf_date: Option<NaiveDate>,
    /// Merchant/counterparty name
    pub lf_merchant: Option<String>,
    /// Description/memo
    pub lf_description: Option<String>,
    /// Is transaction pending
    pub lf_is_pending: Option<bool>,
}

impl Transaction {
    /// Create a new transaction with required fields
    pub fn new(
        account_id: impl Into<String>,
        amount: Decimal,
        transaction_date: NaiveDate,
    ) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4().to_string(),
            account_id: account_id.into(),
            amount,
            description: None,
            notes: None,
            transaction_date,
            posted_date: transaction_date,
            tags: Vec::new(),
            created_at: now,
            updated_at: now,
            deleted_at: None,
            parent_transaction_id: None,
            // CSV Import tracking
            csv_fingerprint: None,
            csv_batch_id: None,
            // Manual flag
            is_manual: false,
            // Auto-tag tracking
            tags_auto_applied: false,
            // SimpleFIN fields
            sf_id: None,
            sf_posted: None,
            sf_amount: None,
            sf_description: None,
            sf_transacted_at: None,
            sf_pending: None,
            sf_extra: None,
            // Lunchflow fields
            lf_id: None,
            lf_account_id: None,
            lf_amount: None,
            lf_currency: None,
            lf_date: None,
            lf_merchant: None,
            lf_description: None,
            lf_is_pending: None,
        }
    }
}
