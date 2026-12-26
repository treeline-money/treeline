//! Balance snapshot domain model

use chrono::{DateTime, NaiveDateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Represents an account balance captured at a point in time
/// Note: source is a freeform string to match Python CLI behavior.
/// Common values include "sync", "manual", "backfill" but any string is accepted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceSnapshot {
    pub id: Uuid,
    pub account_id: Uuid,
    pub balance: Decimal,
    /// When the balance was captured (naive datetime, local time)
    pub snapshot_time: NaiveDateTime,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// How this snapshot was created (e.g., "sync", "manual", "backfill")
    pub source: Option<String>,
}

impl BalanceSnapshot {
    /// Create a new balance snapshot
    pub fn new(account_id: Uuid, balance: Decimal, snapshot_time: NaiveDateTime) -> Self {
        let now = Utc::now();
        Self {
            id: Uuid::new_v4(),
            account_id,
            balance,
            snapshot_time,
            created_at: now,
            updated_at: now,
            source: None,
        }
    }
}
