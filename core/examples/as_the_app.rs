//! Does what the app does when somebody clicks something, for `scripts/household.py`.
//! Like the app, it only calls the core.
//!
//! Usage: as_the_app '{"do": "split", "id": "...", "parts": [...]}'
//! The folder comes from TREELINE_DIR, the password from TL_DB_PASSWORD.

use anyhow::{Context, Result};
use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use treeline_core::services::import::UndoImport;
use treeline_core::services::{
    AccountFields, AccountMode, AccountService, EncryptionService, RuleFields, SplitPart,
    TagChange, TransactionFields, TransactionService,
};
use treeline_core::TreelineContext;

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
enum Action {
    AddTransaction {
        account: String,
        fields: TransactionFields,
    },
    EditTransaction {
        id: String,
        fields: TransactionFields,
    },
    SetTags {
        changes: Vec<TagChange>,
    },
    Delete {
        ids: Vec<String>,
    },
    Split {
        id: String,
        parts: Vec<SplitPart>,
    },
    Unsplit {
        id: String,
    },
    AddAccount {
        fields: AccountFields,
        currency: String,
        balance: Option<Decimal>,
        day: NaiveDate,
    },
    EditAccount {
        id: String,
        fields: AccountFields,
    },
    RemoveAccount {
        id: String,
    },
    AccountMode {
        bank: String,
        account: String,
        mode: AccountMode,
    },
    AddBalance {
        account: String,
        balance: Decimal,
        day: NaiveDate,
    },
    DeleteBalance {
        id: String,
    },
    Recalculate {
        account: String,
        balance: Decimal,
        day: NaiveDate,
    },
    SaveRule {
        rule: RuleFields,
    },
    DeleteRule {
        id: String,
    },
    TagMatching {
        condition: String,
        tags: Vec<String>,
    },
    UndoImport {
        undo: UndoImport,
    },
}

fn main() -> Result<()> {
    let action = std::env::args().nth(1).context("What to do is missing")?;
    let dir = std::path::PathBuf::from(std::env::var("TREELINE_DIR")?);
    let encryption = EncryptionService::new(dir.clone(), dir.join("treeline.duckdb"));
    let key = match std::env::var("TL_DB_PASSWORD") {
        Ok(password) if encryption.is_encrypted()? => {
            Some(encryption.derive_key_for_connection(&password)?)
        }
        _ => None,
    };
    let core = TreelineContext::new(&dir, key.as_deref())?;
    println!("{}", act(&core, serde_json::from_str(&action)?)?);
    Ok(())
}

fn act(core: &TreelineContext, action: Action) -> Result<Value> {
    let transactions = TransactionService::new(core.repository.clone());
    let accounts = AccountService::new(core.repository.clone());
    match action {
        Action::AddTransaction { account, fields } => {
            return Ok(json!(transactions.add(&account, fields)?.id));
        }
        Action::EditTransaction { id, fields } => transactions.edit(&id, &fields)?,
        Action::SetTags { changes } => transactions.set_tags(&changes)?,
        Action::Delete { ids } => transactions.delete(&ids)?,
        Action::Split { id, parts } => {
            let parts = transactions.split(&id, &parts)?;
            return Ok(json!(parts.iter().map(|p| &p.id).collect::<Vec<_>>()));
        }
        Action::Unsplit { id } => transactions.unsplit(&id)?,
        Action::AddAccount {
            fields,
            currency,
            balance,
            day,
        } => {
            let balance = balance.map(|balance| (balance, day));
            return Ok(json!(accounts.create(fields, &currency, balance)?));
        }
        Action::EditAccount { id, fields } => accounts.edit(&id, fields)?,
        Action::RemoveAccount { id } => core.repository.delete_account(&id)?,
        Action::AccountMode {
            bank,
            account,
            mode,
        } => core.sync_service.set_account_mode(&bank, &account, mode)?,
        Action::AddBalance {
            account,
            balance,
            day,
        } => core.balance_service.add(&account, balance, day)?,
        Action::DeleteBalance { id } => core.balance_service.delete(&id)?,
        Action::Recalculate {
            account,
            balance,
            day,
        } => {
            core.balance_service
                .backfill_execute(&account, balance, day, None, None)?;
        }
        Action::SaveRule { rule } => core.tag_service.save_rule(&rule)?,
        Action::DeleteRule { id } => core.tag_service.delete_rule(&id)?,
        Action::TagMatching { condition, tags } => {
            return Ok(json!(core.tag_service.tag_matching(&condition, &tags)?));
        }
        Action::UndoImport { undo } => core.import_service.undo(&undo)?,
    }
    Ok(Value::Null)
}
