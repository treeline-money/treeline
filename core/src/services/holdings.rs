//! Investment holdings settings: which linked accounts collect holdings.
//!
//! Holdings are opt-in per account via `accountSettings.<provider id>.holdings`
//! in the integration's settings, next to `balancesOnly` and `disabled`.
//! Only Lunch Flow reports holdings today.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use serde::Serialize;

use crate::adapters::duckdb::DuckDbRepository;

#[derive(Debug, Clone, Serialize)]
pub struct HoldingsAccount {
    pub account_id: String,
    pub name: String,
    pub integration: String,
    pub holdings_enabled: bool,
    /// Set to Skip in sync settings: no holdings are fetched even if enabled.
    pub skipped: bool,
    /// Latest holdings snapshot date (UTC), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_snapshot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub positions: Option<i64>,
}

pub struct HoldingsService {
    repository: Arc<DuckDbRepository>,
}

impl HoldingsService {
    pub fn new(repository: Arc<DuckDbRepository>) -> Self {
        Self { repository }
    }

    /// Accounts from integrations that support holdings, with their setting.
    pub fn list(&self) -> Result<Vec<HoldingsAccount>> {
        let integrations: HashMap<String, serde_json::Value> = self
            .repository
            .get_integrations()?
            .into_iter()
            .map(|i| (i.name, i.settings))
            .collect();
        let latest = self.repository.get_latest_holdings_by_account()?;
        let mut out = Vec::new();
        for account in self.repository.get_accounts()? {
            let Some((integration, ext_id)) = provider_id(&account) else {
                continue;
            };
            let Some(settings) = integrations.get(integration) else {
                continue;
            };
            let acc = settings
                .get("accountSettings")
                .and_then(|m| m.get(&ext_id));
            let flag = |k: &str| {
                acc.and_then(|a| a.get(k))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            };
            let snap = latest.get(&account.id.to_string());
            out.push(HoldingsAccount {
                account_id: account.id.to_string(),
                name: account.nickname.clone().unwrap_or_else(|| account.name.clone()),
                integration: integration.to_string(),
                holdings_enabled: flag("holdings"),
                skipped: flag("disabled"),
                latest_snapshot: snap.map(|(d, _)| d.clone()),
                positions: snap.map(|(_, n)| *n),
            });
        }
        out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(out)
    }

    /// Turn holdings on or off for accounts given by Treeline account ID or
    /// exact name (case-insensitive). Turning off keeps existing history.
    /// Fails without changing anything if any account can't be resolved.
    pub fn set(&self, accounts: &[String], enabled: bool) -> Result<Vec<HoldingsAccount>> {
        if accounts.is_empty() {
            return Err(anyhow!("No accounts given"));
        }
        let all = self.repository.get_accounts()?;
        let mut targets: Vec<(&'static str, String)> = Vec::new();
        for wanted in accounts {
            let w = wanted.trim();
            let matches: Vec<_> = all
                .iter()
                .filter(|a| {
                    a.id.to_string().eq_ignore_ascii_case(w)
                        || a.name.eq_ignore_ascii_case(w)
                        || a.nickname.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(w))
                })
                .collect();
            let account = match matches.as_slice() {
                [one] => *one,
                [] => return Err(anyhow!("No account matches \"{}\"", w)),
                _ => {
                    return Err(anyhow!(
                        "\"{}\" matches {} accounts; use the account_id",
                        w,
                        matches.len()
                    ))
                }
            };
            match provider_id(account) {
                Some((integration, ext)) => targets.push((integration, ext)),
                None => {
                    return Err(anyhow!(
                        "\"{}\" isn't synced from Lunch Flow; only Lunch Flow reports holdings",
                        account.name
                    ))
                }
            }
        }

        let mut integrations: HashMap<String, serde_json::Value> = self
            .repository
            .get_integrations()?
            .into_iter()
            .map(|i| (i.name, i.settings))
            .collect();
        for (integration, ext) in &targets {
            let settings = integrations
                .get_mut(*integration)
                .ok_or_else(|| anyhow!("{} is not set up", integration))?;
            let root = settings
                .as_object_mut()
                .ok_or_else(|| anyhow!("{} settings are not an object", integration))?;
            let map = root
                .entry("accountSettings")
                .or_insert_with(|| serde_json::json!({}));
            let map = map
                .as_object_mut()
                .ok_or_else(|| anyhow!("accountSettings is not an object"))?;
            let entry = map.entry(ext.clone()).or_insert_with(|| serde_json::json!({}));
            entry
                .as_object_mut()
                .ok_or_else(|| anyhow!("account settings are not an object"))?
                .insert("holdings".to_string(), serde_json::json!(enabled));
        }
        let mut touched: Vec<&str> = targets.iter().map(|(i, _)| *i).collect();
        touched.dedup();
        for integration in touched {
            self.repository
                .upsert_integration(integration, &integrations[integration])?;
        }
        self.list()
    }
}

/// (integration, provider account id) for accounts from a holdings-capable
/// integration.
fn provider_id(account: &crate::domain::Account) -> Option<(&'static str, String)> {
    account.lf_id.clone().map(|ext| ("lunchflow", ext))
}
