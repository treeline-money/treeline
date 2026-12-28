//! Investment holdings settings: which linked accounts collect holdings.
//!
//! Holdings are opt-in per account via `accountSettings.<provider id>.holdings`
//! in the integration's settings, next to `balancesOnly` and `disabled`.
//! Only Lunch Flow reports holdings today.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use chrono::{NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Serialize;

use crate::adapters::duckdb::DuckDbRepository;
use crate::domain::AllocationPart;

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

/// Asset classes a security's value can be split into.
pub const ASSET_CLASSES: &[&str] = &["stock", "bond", "real_estate", "cash", "other"];
/// Classes that can carry a region.
pub const REGIONAL_CLASSES: &[&str] = &["stock", "bond", "real_estate"];
/// Regions, relative to the user's home market.
pub const REGIONS: &[&str] = &["domestic", "international"];

/// Breakdowns older than this are reported as stale.
pub const ALLOCATION_STALE_DAYS: i64 = 365;

/// One slice of a breakdown as given and shown: percent of the security.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct ClassWeight {
    pub asset_class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Percent of the security, 0-100.
    pub percent: Decimal,
}

#[derive(Debug, Clone, Serialize)]
pub struct AllocationSnapshot {
    pub security_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub as_of: String,
    pub breakdown: Vec<ClassWeight>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HeldSecurity {
    pub security_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ticker: Option<String>,
    /// Value across all accounts' latest snapshots, in `currency`.
    pub value: Decimal,
    pub currency: String,
    pub accounts: Vec<String>,
    /// Date of the newest breakdown, for stale entries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allocation_as_of: Option<String>,
}

/// How much of what's held in one currency has a breakdown.
#[derive(Debug, Clone, Serialize)]
pub struct ClassifiedValue {
    pub currency: String,
    pub total_value: Decimal,
    pub classified_percent: Decimal,
}

/// What's left to classify, biggest first (one currency after the other).
#[derive(Debug, Clone, Serialize)]
pub struct ClassificationReport {
    /// Total value of the latest holdings. Left out if they're in several
    /// currencies: those can't be added together, see `by_currency`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_value: Option<Decimal>,
    /// Share of that value with a breakdown, 0-100.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classified_percent: Option<Decimal>,
    /// The same for each currency.
    pub by_currency: Vec<ClassifiedValue>,
    pub unclassified: Vec<HeldSecurity>,
    /// Held securities whose newest breakdown is over a year old.
    pub stale: Vec<HeldSecurity>,
}

/// Check a breakdown given in percent and turn it into fractions summing to 1.
fn validate_breakdown(breakdown: &[ClassWeight]) -> Result<Vec<AllocationPart>> {
    if breakdown.is_empty() {
        return Err(anyhow!("No asset classes given"));
    }
    let mut seen: std::collections::HashSet<(String, Option<String>)> = Default::default();
    let mut sum = Decimal::ZERO;
    let mut out = Vec::new();
    for part in breakdown {
        let class = part.asset_class.trim().to_lowercase();
        if !ASSET_CLASSES.contains(&class.as_str()) {
            return Err(anyhow!(
                "Unknown asset class \"{}\"; use one of: {}",
                class,
                ASSET_CLASSES.join(", ")
            ));
        }
        let region = part
            .region
            .as_deref()
            .map(|r| r.trim().to_lowercase())
            .filter(|r| !r.is_empty());
        let label = match &region {
            Some(r) => format!("{} {}", r, class),
            None => class.clone(),
        };
        if let Some(r) = &region {
            if !REGIONS.contains(&r.as_str()) {
                return Err(anyhow!(
                    "Unknown region \"{}\"; use domestic or international",
                    r
                ));
            }
            if !REGIONAL_CLASSES.contains(&class.as_str()) {
                return Err(anyhow!("{} has no region", class));
            }
        }
        if !seen.insert((class.clone(), region.clone())) {
            return Err(anyhow!("{} is listed twice", label));
        }
        if part.percent <= Decimal::ZERO || part.percent > Decimal::from(100) {
            return Err(anyhow!(
                "{} must be more than 0 and at most 100 percent",
                label
            ));
        }
        sum += part.percent;
        out.push(AllocationPart {
            asset_class: class,
            region,
            weight: (part.percent / Decimal::from(100)).round_dp(6),
        });
    }
    for class in REGIONAL_CLASSES {
        let unspecified = seen.contains(&(class.to_string(), None));
        let regional = seen.iter().any(|(c, r)| c == class && r.is_some());
        if unspecified && regional {
            return Err(anyhow!(
                "{} is given both with and without a region; use one or the other",
                class
            ));
        }
    }
    if (sum - Decimal::from(100)).abs() > Decimal::new(1, 2) {
        return Err(anyhow!(
            "Percentages add up to {}, not 100",
            sum.normalize()
        ));
    }
    Ok(out)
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
            let acc = settings.get("accountSettings").and_then(|m| m.get(&ext_id));
            let flag = |k: &str| {
                acc.and_then(|a| a.get(k))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            };
            let snap = latest.get(&account.id.to_string());
            out.push(HoldingsAccount {
                account_id: account.id.to_string(),
                name: account
                    .nickname
                    .clone()
                    .unwrap_or_else(|| account.name.clone()),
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
            let account = find_account(&all, wanted)?;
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
            let entry = map
                .entry(ext.clone())
                .or_insert_with(|| serde_json::json!({}));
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

impl HoldingsService {
    /// Record an asset-class breakdown, dated `as_of` (default today, UTC), for
    /// the given securities and/or every security in an account's latest
    /// holdings. A breakdown for the same security and date is replaced; older
    /// ones are kept as history. Percentages must add up to 100. Nothing is
    /// saved if any security or account can't be resolved.
    pub fn classify(
        &self,
        securities: &[String],
        account: Option<&str>,
        breakdown: &[ClassWeight],
        source: Option<&str>,
        as_of: Option<NaiveDate>,
    ) -> Result<Vec<AllocationSnapshot>> {
        let weights = validate_breakdown(breakdown)?;
        let today = Utc::now().date_naive();
        let as_of = as_of.unwrap_or(today);
        if as_of > today {
            return Err(anyhow!("as_of {} is in the future", as_of));
        }
        let mut targets = self.resolve_securities(securities)?;
        if let Some(account) = account {
            let account_id = self.resolve_account(account)?.id.to_string();
            let held: Vec<_> = self
                .repository
                .get_latest_positions()?
                .into_iter()
                .filter(|p| p.0 == account_id)
                .map(|p| (p.1, p.2))
                .collect();
            if held.is_empty() {
                return Err(anyhow!("\"{}\" has no holdings yet", account));
            }
            targets.extend(held);
        }
        if targets.is_empty() {
            return Err(anyhow!("No securities given"));
        }
        targets.sort_by(|a, b| a.0.cmp(&b.0));
        targets.dedup_by(|a, b| a.0 == b.0);
        let source = source.map(str::trim).filter(|s| !s.is_empty());
        self.repository
            .save_allocation_snapshots(&targets, as_of, &weights, source)?;
        let keys: std::collections::HashSet<&str> = targets.iter().map(|t| t.0.as_str()).collect();
        Ok(self
            .allocation_snapshots()?
            .into_iter()
            .filter(|s| keys.contains(s.security_key.as_str()) && s.as_of == as_of.to_string())
            .collect())
    }

    /// Delete every breakdown (all dates) of these securities.
    pub fn clear_classification(&self, securities: &[String]) -> Result<usize> {
        let keys: Vec<String> = self
            .resolve_securities(securities)?
            .into_iter()
            .map(|t| t.0)
            .collect();
        if keys.is_empty() {
            return Err(anyhow!("No securities given"));
        }
        self.repository.delete_allocation_snapshots(&keys)
    }

    /// Every stored breakdown, oldest first per security.
    pub fn allocation_snapshots(&self) -> Result<Vec<AllocationSnapshot>> {
        Ok(self
            .repository
            .get_allocation_snapshots()?
            .into_iter()
            .map(
                |(security_key, as_of, name, breakdown, source)| AllocationSnapshot {
                    security_key,
                    name,
                    as_of,
                    breakdown: breakdown
                        .into_iter()
                        .map(|p| ClassWeight {
                            asset_class: p.asset_class,
                            region: p.region,
                            percent: (p.weight * Decimal::from(100)).normalize(),
                        })
                        .collect(),
                    source,
                },
            )
            .collect())
    }

    /// Held securities without a breakdown, and those with a stale one,
    /// biggest value first.
    pub fn classification_report(&self) -> Result<ClassificationReport> {
        let names: HashMap<String, String> = self
            .repository
            .get_accounts()?
            .into_iter()
            .map(|a| (a.id.to_string(), a.nickname.unwrap_or(a.name)))
            .collect();
        let mut newest: HashMap<String, String> = HashMap::new();
        for s in self.repository.get_allocation_snapshots()? {
            newest.insert(s.0, s.1); // ordered oldest first, so the last wins
        }
        let stale_before =
            (Utc::now().date_naive() - chrono::Duration::days(ALLOCATION_STALE_DAYS)).to_string();

        let mut by_key: BTreeMap<(String, String), HeldSecurity> = Default::default();
        // Currency -> total and classified value
        let mut totals: BTreeMap<String, (Decimal, Decimal)> = Default::default();
        for (account_id, key, name, ticker, _cusip, value, currency) in
            self.repository.get_latest_positions()?
        {
            let value = value.unwrap_or_default();
            let (total, classified) = totals.entry(currency.clone()).or_default();
            *total += value;
            if newest.contains_key(&key) {
                *classified += value;
            }
            let entry = by_key
                .entry((key.clone(), currency.clone()))
                .or_insert_with(|| HeldSecurity {
                    security_key: key.clone(),
                    name: name.clone(),
                    ticker: ticker.clone(),
                    value: Decimal::ZERO,
                    currency,
                    accounts: Vec::new(),
                    allocation_as_of: newest.get(&key).cloned(),
                });
            entry.value += value;
            let account = names.get(&account_id).cloned().unwrap_or(account_id);
            if !entry.accounts.contains(&account) {
                entry.accounts.push(account);
            }
        }
        let mut unclassified = Vec::new();
        let mut stale = Vec::new();
        for s in by_key.into_values() {
            match &s.allocation_as_of {
                None => unclassified.push(s),
                Some(d) if *d < stale_before => stale.push(s),
                Some(_) => {}
            }
        }
        let biggest_first = |a: &HeldSecurity, b: &HeldSecurity| {
            a.currency
                .cmp(&b.currency)
                .then_with(|| b.value.cmp(&a.value))
        };
        unclassified.sort_by(biggest_first);
        stale.sort_by(biggest_first);
        let by_currency: Vec<ClassifiedValue> = totals
            .into_iter()
            .map(|(currency, (total_value, classified))| ClassifiedValue {
                currency,
                total_value,
                classified_percent: if total_value.is_zero() {
                    Decimal::ZERO
                } else {
                    (classified * Decimal::from(100) / total_value).round_dp(1)
                },
            })
            .collect();
        let (total_value, classified_percent) = match by_currency.as_slice() {
            [] => (Some(Decimal::ZERO), Some(Decimal::ZERO)),
            [only] => (Some(only.total_value), Some(only.classified_percent)),
            _ => (None, None),
        };
        Ok(ClassificationReport {
            total_value,
            classified_percent,
            by_currency,
            unclassified,
            stale,
        })
    }

    /// Resolve securities to (security_key, name). Matches, case-insensitive,
    /// the security_key, ticker, CUSIP or exact name of a currently held
    /// position, then of a stored breakdown; a value that looks like a
    /// security key (cusip:/isin:/ticker:/name:) is accepted as is.
    fn resolve_securities(&self, wanted: &[String]) -> Result<Vec<(String, Option<String>)>> {
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        let held = self.repository.get_latest_positions()?;
        let stored = self.repository.get_allocation_snapshots()?;
        let mut out = Vec::new();
        for w in wanted {
            let w = w.trim();
            let eq = |s: &Option<String>| s.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(w));
            let mut keys: Vec<(String, Option<String>)> = held
                .iter()
                .filter(|p| p.1.eq_ignore_ascii_case(w) || eq(&p.2) || eq(&p.3) || eq(&p.4))
                .map(|p| (p.1.clone(), p.2.clone()))
                .collect();
            if keys.is_empty() {
                keys = stored
                    .iter()
                    .filter(|s| s.0.eq_ignore_ascii_case(w) || eq(&s.2))
                    .map(|s| (s.0.clone(), s.2.clone()))
                    .collect();
            }
            keys.sort_by(|a, b| a.0.cmp(&b.0));
            keys.dedup_by(|a, b| a.0 == b.0);
            match keys.len() {
                1 => out.push(keys.remove(0)),
                0 => {
                    let lower = w.to_lowercase();
                    if ["cusip:", "isin:", "ticker:", "name:"]
                        .iter()
                        .any(|p| lower.starts_with(p))
                    {
                        out.push((w.to_string(), None));
                    } else {
                        return Err(anyhow!("No held security matches \"{}\"", w));
                    }
                }
                _ => {
                    return Err(anyhow!(
                        "\"{}\" matches several securities ({}); use the security_key",
                        w,
                        keys.iter()
                            .map(|k| k.0.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                }
            }
        }
        Ok(out)
    }
}

impl HoldingsService {
    fn resolve_account(&self, wanted: &str) -> Result<crate::domain::Account> {
        let all = self.repository.get_accounts()?;
        find_account(&all, wanted).cloned()
    }
}

/// An account by Treeline ID, name or nickname (case-insensitive).
fn find_account<'a>(
    all: &'a [crate::domain::Account],
    wanted: &str,
) -> Result<&'a crate::domain::Account> {
    let w = wanted.trim();
    let matches: Vec<_> = all
        .iter()
        .filter(|a| {
            a.id.to_string().eq_ignore_ascii_case(w)
                || a.name.eq_ignore_ascii_case(w)
                || a.nickname
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(w))
        })
        .collect();
    match matches.as_slice() {
        [one] => Ok(*one),
        [] => Err(anyhow!("No account matches \"{}\"", w)),
        _ => Err(anyhow!(
            "\"{}\" matches {} accounts; use the account_id",
            w,
            matches.len()
        )),
    }
}

/// (integration, provider account id) for accounts from a holdings-capable
/// integration.
fn provider_id(account: &crate::domain::Account) -> Option<(&'static str, String)> {
    account.lf_id.clone().map(|ext| ("lunchflow", ext))
}
