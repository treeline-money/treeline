//! Changes people make to transactions. Each one happens completely or not at all.

use std::sync::Arc;

use anyhow::{bail, Context, Result};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;
use uuid::Uuid;

use crate::adapters::duckdb::DuckDbRepository;
use crate::domain::Transaction;

/// What people can fill in themselves
#[derive(Debug, Clone, Deserialize)]
pub struct TransactionFields {
    pub description: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    pub amount: Decimal,
    pub transaction_date: NaiveDate,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// One part of a transaction that's split
#[derive(Debug, Clone, Deserialize)]
pub struct SplitPart {
    pub description: Option<String>,
    pub amount: Decimal,
}

/// The tags a transaction should have
#[derive(Debug, Clone, Deserialize)]
pub struct TagChange {
    pub transaction_id: String,
    pub tags: Vec<String>,
}

pub struct TransactionService {
    repository: Arc<DuckDbRepository>,
}

impl TransactionService {
    pub fn new(repository: Arc<DuckDbRepository>) -> Self {
        Self { repository }
    }

    /// Add a transaction by hand.
    pub fn add(&self, account_id: &str, fields: TransactionFields) -> Result<Transaction> {
        let mut tx = Transaction::new(
            Uuid::new_v4(),
            account_id.parse().context("Invalid account")?,
            fields.amount,
            fields.transaction_date,
        );
        tx.description = fields.description;
        tx.notes = fields.notes;
        tx.tags = fields.tags;
        tx.is_manual = true;
        self.repository
            .bulk_insert_transactions(std::slice::from_ref(&tx))?;
        Ok(tx)
    }

    pub fn edit(&self, id: &str, fields: &TransactionFields) -> Result<()> {
        self.repository.edit_transaction(id, fields)
    }

    /// Set tags by hand: they no longer count as added by a rule.
    pub fn set_tags(&self, changes: &[TagChange]) -> Result<()> {
        self.repository.set_transaction_tags(changes)
    }

    pub fn delete(&self, ids: &[String]) -> Result<()> {
        self.repository.delete_transactions(ids)
    }

    /// Replace a transaction by parts that add up to it.
    pub fn split(&self, id: &str, parts: &[SplitPart]) -> Result<Vec<Transaction>> {
        let whole = self
            .repository
            .get_transaction_by_id(id)?
            .filter(|tx| tx.deleted_at.is_none())
            .context("This transaction doesn't exist anymore")?;
        if whole.parent_transaction_id.is_some() {
            bail!("This transaction is already part of a split");
        }
        let parts: Vec<_> = parts.iter().filter(|p| !p.amount.is_zero()).collect();
        let total: Decimal = parts.iter().map(|p| p.amount).sum();
        if parts.is_empty() || (total - whole.amount).abs() > Decimal::new(1, 2) {
            bail!("The parts have to add up to {}", whole.amount);
        }
        let parts: Vec<_> = parts
            .into_iter()
            .map(|part| {
                let mut tx = Transaction::new(
                    Uuid::new_v4(),
                    whole.account_id,
                    part.amount,
                    whole.transaction_date,
                );
                tx.description = part.description.clone();
                tx.tags = whole.tags.clone();
                tx.parent_transaction_id = Some(whole.id);
                tx
            })
            .collect();
        self.repository.split_transaction(id, &parts)?;
        Ok(parts)
    }

    /// Bring back a transaction that was split, instead of its parts.
    pub fn unsplit(&self, id: &str) -> Result<()> {
        self.repository.unsplit_transaction(id)
    }
}
