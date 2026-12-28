//! Accounts people add and change themselves.

use std::sync::Arc;

use anyhow::{ensure, Result};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;

use super::balance::typed_snapshot;
use crate::adapters::duckdb::DuckDbRepository;
use crate::domain::Account;

/// What people can fill in. Anything left empty isn't stored.
#[derive(Debug, Clone, Deserialize)]
pub struct AccountFields {
    pub name: String,
    pub nickname: Option<String>,
    pub institution_name: Option<String>,
    pub account_type: Option<String>,
    /// "asset" or "liability"
    pub classification: String,
    /// Three letters, like EUR. Without it, a new account gets the one from Settings, and
    /// another one keeps what it has.
    pub currency: Option<String>,
}

impl AccountFields {
    /// Only a name and a type, which tells whether it's an asset or a liability.
    pub fn new(name: &str, account_type: Option<&str>) -> Self {
        Self {
            name: name.to_string(),
            nickname: None,
            institution_name: None,
            account_type: account_type.map(String::from),
            classification: Account::compute_classification(account_type),
            currency: None,
        }
    }

    fn cleaned(self) -> Result<Self> {
        let filled_in = |text: Option<String>| {
            let text = text?.trim().to_string();
            (!text.is_empty()).then_some(text)
        };
        let fields = Self {
            name: self.name.trim().to_string(),
            nickname: filled_in(self.nickname),
            institution_name: filled_in(self.institution_name),
            account_type: filled_in(self.account_type),
            classification: self.classification,
            currency: filled_in(self.currency).map(|code| code.to_uppercase()),
        };
        ensure!(!fields.name.is_empty(), "The account needs a name");
        ensure!(
            ["asset", "liability"].contains(&fields.classification.as_str()),
            "An account is an asset or a liability"
        );
        let is_currency =
            |code: &str| code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase());
        ensure!(
            fields.currency.as_deref().is_none_or(is_currency),
            "A currency is three letters, like EUR"
        );
        Ok(fields)
    }
}

pub struct AccountService {
    repository: Arc<DuckDbRepository>,
}

impl AccountService {
    pub fn new(repository: Arc<DuckDbRepository>) -> Self {
        Self { repository }
    }

    /// Add an account, with what it had at the end of a day if that's known.
    /// For a card or loan that's what's owed, see `Account::stored_balance`.
    /// `currency` is the one from Settings, for if none was chosen.
    pub fn create(
        &self,
        fields: AccountFields,
        currency: &str,
        balance: Option<(Decimal, NaiveDate)>,
    ) -> Result<String> {
        let mut fields = fields.cleaned()?;
        if fields.currency.is_none() {
            fields.currency = Some(currency.to_string());
            fields = fields.cleaned()?;
        }
        let mut account = Account::new(fields.name);
        account.nickname = fields.nickname;
        account.institution_name = fields.institution_name;
        account.account_type = fields.account_type;
        account.classification = Some(fields.classification);
        account.currency = fields.currency.unwrap_or(account.currency);
        account.is_manual = true;
        let balance = balance.map(|(typed, day)| typed_snapshot(&account, typed, day));
        self.repository.create_account(&account, balance.as_ref())?;
        Ok(account.id.to_string())
    }

    pub fn edit(&self, id: &str, fields: AccountFields) -> Result<()> {
        let fields = fields.cleaned()?;
        if let Some(currency) = &fields.currency {
            // The next sync would change it back.
            let account = self.repository.get_account_by_id(id)?;
            let from_bank = |a: &Account| a.sf_id.is_some() || a.lf_id.is_some();
            ensure!(
                !account.is_some_and(|a| from_bank(&a) && a.currency != *currency),
                "The bank says which currency this account has, so it can't be changed here"
            );
        }
        self.repository.edit_account(id, &fields)
    }
}
