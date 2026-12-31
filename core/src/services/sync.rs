//! Sync service - synchronize accounts and transactions from integrations

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

use crate::adapters::demo::DemoDataProvider;
use crate::adapters::duckdb::DuckDbRepository;
use crate::adapters::lunchflow::LunchflowProvider;
use crate::adapters::simplefin::{SimpleFINProvider, DAYS_PER_REQUEST};
use crate::ports::{
    DataAggregationProvider, FetchTransactionsResult, IntegrationProvider, IssueKind, ProviderIssue,
};
use crate::services::{CompactService, TagService};

/// Auto-compact after sync only once at least this share of the database
/// file's blocks are free. `tl compact` still compacts unconditionally.
const AUTO_COMPACT_MIN_FREE_RATIO: f64 = 0.2;

/// Holdings snapshots newer than this many days are all kept; older ones are
/// thinned to the last snapshot of each calendar month.
pub const HOLDINGS_DAILY_RETENTION_DAYS: i64 = 90;

/// Provider account IDs with `holdings: true` that are not skipped.
pub fn holdings_enabled_accounts(settings: &serde_json::Value) -> Vec<String> {
    settings
        .get("accountSettings")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .filter(|(_, a)| {
                    a.get("holdings").and_then(|v| v.as_bool()).unwrap_or(false)
                        && !a.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false)
                })
                .map(|(k, _)| k.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// How many days a sync goes back from where the last one stopped, because some
/// transactions settle late
const OVERLAP_DAYS: i64 = 7;
/// How old what SimpleFIN has from a bank can be before a sync goes further back. It
/// normally asks each bank once a day. With the overlap, this fits in one request.
const MAX_SIMPLEFIN_DELAY_DAYS: i64 = 37;
/// How far back an account's first sync goes. SimpleFIN gives 90 days, with today.
const FIRST_SYNC_DAYS: i64 = 89;
/// `from` date for Lunch Flow accounts with no transactions yet: early enough
/// to mean "everything the bank provides".
const LUNCHFLOW_HISTORY_START: NaiveDate = match NaiveDate::from_ymd_opt(2000, 1, 1) {
    Some(d) => d,
    None => panic!("valid date"),
};

/// The time. For the made-up family in `scripts/household.py` it's what a file says, so
/// that months go by in minutes. What people use doesn't have this.
fn now() -> DateTime<Utc> {
    let pretend = std::env::var_os("TL_PRETEND_NOW").filter(|_| cfg!(debug_assertions));
    let time = pretend.map(|file| std::fs::read_to_string(file).unwrap());
    time.map_or_else(Utc::now, |time| time.trim().parse().unwrap())
}

/// Sync service for account and transaction synchronization
pub struct SyncService {
    repository: Arc<DuckDbRepository>,
    tag_service: TagService,
    _treeline_dir: PathBuf,
    providers: HashMap<String, Arc<dyn DataAggregationProvider>>,
    integration_providers: HashMap<String, Arc<dyn IntegrationProvider>>,
}

impl SyncService {
    pub fn new(repository: Arc<DuckDbRepository>, treeline_dir: PathBuf) -> Self {
        let mut providers: HashMap<String, Arc<dyn DataAggregationProvider>> = HashMap::new();
        let mut integration_providers: HashMap<String, Arc<dyn IntegrationProvider>> =
            HashMap::new();

        // Register built-in providers
        let demo = Arc::new(DemoDataProvider::new());
        providers.insert("demo".to_string(), demo.clone());
        integration_providers.insert("demo".to_string(), demo);

        let simplefin = Arc::new(SimpleFINProvider::new());
        providers.insert("simplefin".to_string(), simplefin.clone());
        integration_providers.insert("simplefin".to_string(), simplefin);

        // Register Lunchflow provider (global bank connections)
        let lunchflow = Arc::new(LunchflowProvider::new());
        providers.insert("lunchflow".to_string(), lunchflow.clone());
        integration_providers.insert("lunchflow".to_string(), lunchflow);

        let tag_service = TagService::new(repository.clone());

        Self {
            repository,
            tag_service,
            _treeline_dir: treeline_dir,
            providers,
            integration_providers,
        }
    }

    /// Sync from all integrations or a specific one
    ///
    /// If `balances_only` is true, skips transaction fetching entirely.
    /// This is useful for users who just want to track account balances.
    ///
    /// If `lookback_days` is provided, it overrides the default lookback window
    /// (7 days for incremental syncs, 90 days for initial syncs).
    pub fn sync(
        &self,
        integration: Option<&str>,
        dry_run: bool,
        balances_only: bool,
        lookback_days: Option<i64>,
    ) -> Result<SyncResult> {
        let integrations = self.repository.get_integrations()?;
        let mut results = Vec::new();

        if integrations.is_empty() {
            anyhow::bail!("No integrations configured");
        }

        let integrations_to_sync: Vec<_> = if let Some(name) = integration {
            // Case-insensitive: callers (especially AI agents via MCP) see
            // display names like "SimpleFIN" while the table stores
            // "simplefin" — an exact match here used to reject those with a
            // misleading "No integrations configured".
            let matched: Vec<_> = integrations
                .iter()
                .filter(|i| i.name.eq_ignore_ascii_case(name))
                .collect();
            if matched.is_empty() {
                anyhow::bail!(
                    "Integration '{}' not found. Configured: {}",
                    name,
                    integrations
                        .iter()
                        .map(|i| i.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            matched
        } else {
            integrations.iter().collect()
        };

        // With several integrations, one failing (a bank down, a lapsed
        // subscription) mustn't stop the others: its result carries the
        // error instead. A sync of a single integration, or one where every
        // integration fails, still fails as a whole.
        let total = integrations_to_sync.len();
        let mut failures: Vec<String> = Vec::new();
        for int in integrations_to_sync {
            let result = match self.sync_integration(
                &int.name,
                &int.settings,
                dry_run,
                balances_only,
                lookback_days,
            ) {
                Ok(result) => result,
                Err(e) if total > 1 => {
                    failures.push(format!("{}: {:#}", int.name, e));
                    results.push(IntegrationSyncResult::failed(&int.name, &e));
                    continue;
                }
                Err(e) => return Err(e),
            };
            // Freshness proof for agents: only a clean, full sync counts. A
            // provider warning can mean an account's transactions were never
            // fetched (a bank needing re-auth, a failed request), and a
            // balances-only sync doesn't fetch transactions at all; either
            // would make "count unchanged" look like "nothing new".
            let clean = !dry_run
                && !balances_only
                && result.error.is_none()
                && result.provider_warnings.is_empty()
                && result.sync_type != "paused";
            if clean {
                if let Err(e) = self
                    .repository
                    .mark_integration_synced(&int.name, Utc::now())
                {
                    eprintln!(
                        "Warning: could not record sync time for {}: {}",
                        int.name, e
                    );
                }
            }
            results.push(result);
        }

        // Best-effort auto-compact after a real sync, but only when there is
        // space worth reclaiming: compaction rewrites the whole database file,
        // which on a small hub VM is a large share of a sync's time and memory.
        // Failures here shouldn't bubble up and fail the sync itself.
        if !dry_run {
            let worth_it = self
                .repository
                .free_block_ratio()
                .map(|ratio| ratio >= AUTO_COMPACT_MIN_FREE_RATIO)
                .unwrap_or(true);
            if worth_it {
                if let Err(e) = CompactService::new(self.repository.clone()).compact() {
                    eprintln!("Warning: auto-compact after sync failed: {}", e);
                }
            }
        }

        if total > 1 && failures.len() == total {
            anyhow::bail!("Every integration failed to sync:\n{}", failures.join("\n"));
        }

        Ok(SyncResult {
            results,
            new_accounts_without_type: Vec::new(),
        })
    }

    /// Provider issues as sync issues: duplicates (the same problem reported
    /// by both the accounts and the transactions request) dropped, provider
    /// account IDs resolved to Treeline accounts.
    fn sync_issues(
        &self,
        issues: Vec<ProviderIssue>,
        external_to_internal: &HashMap<String, String>,
    ) -> Vec<SyncIssue> {
        if issues.is_empty() {
            return Vec::new();
        }
        let names: HashMap<String, String> = self
            .repository
            .get_accounts()
            .map(|accounts| {
                accounts
                    .into_iter()
                    .map(|a| (a.id, a.nickname.unwrap_or(a.name)))
                    .collect()
            })
            .unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        issues
            .into_iter()
            .filter(|i| seen.insert(i.clone()))
            .map(|i| {
                let account = i
                    .provider_account_id
                    .as_ref()
                    .and_then(|ext| external_to_internal.get(ext));
                SyncIssue {
                    kind: i.kind,
                    code: i.code,
                    message: i.message,
                    account_id: account.map(|id| id.to_string()),
                    account_name: account.and_then(|id| names.get(id).cloned()),
                    connection: i.connection,
                }
            })
            .collect()
    }

    fn sync_integration(
        &self,
        name: &str,
        settings: &serde_json::Value,
        dry_run: bool,
        balances_only: bool,
        lookback_days: Option<i64>,
    ) -> Result<IntegrationSyncResult> {
        // Check if integration is paused
        if settings
            .get("paused")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            return Ok(IntegrationSyncResult {
                integration: name.to_string(),
                accounts_synced: 0,
                transactions_synced: 0,
                transaction_stats: TransactionStats {
                    discovered: 0,
                    new: 0,
                    skipped: 0,
                },
                sync_type: "paused".to_string(),
                start_date: String::new(),
                end_date: String::new(),
                provider_warnings: vec![],
                issues: vec![],
                lookback_days: None,
                error: None,
                auto_tag_failures: vec![],
                discovered_accounts: vec![],
                holdings: None,
            });
        }

        // Look up provider by name
        let provider = self
            .providers
            .get(name)
            .ok_or_else(|| anyhow::anyhow!("Unknown provider: {}", name))?;

        let now = now();
        let end_date = now.naive_utc().date();
        let synced_until = self.repository.synced_until(name)?;
        // Which day to fetch an account's transactions from. That's up to the account:
        // one bank can be disconnected for weeks while the others go on.
        let start_of = |account_id: Option<&String>| match (
            lookback_days,
            account_id.and_then(|id| synced_until.get(id)),
        ) {
            (Some(days), _) => end_date - Duration::days(days),
            (None, Some(until)) => {
                let start = end_date.min(until.day) - Duration::days(OVERLAP_DAYS);
                // Versions that didn't keep track could leave something out. Get it, once.
                let whole = end_date - Duration::days(FIRST_SYNC_DAYS);
                if until.complete {
                    start
                } else {
                    start.min(whole)
                }
            }
            // Lunch Flow gives all it has. SimpleFIN has a limit.
            (None, None) if name == "lunchflow" => LUNCHFLOW_HISTORY_START,
            (None, None) => end_date - Duration::days(FIRST_SYNC_DAYS),
        };
        // For showing. Accounts that were away for a while start earlier.
        let start_date = match synced_until.keys().map(|id| start_of(Some(id))).max() {
            Some(day) => day,
            None => end_date - Duration::days(lookback_days.unwrap_or(FIRST_SYNC_DAYS)),
        };
        let sync_type = if synced_until.is_empty() {
            "initial"
        } else {
            "incremental"
        };

        // Fetch accounts from provider
        let accounts_result = provider.get_accounts(settings)?;
        let mut provider_warnings = accounts_result.warnings;
        let mut provider_issues = accounts_result.issues;
        let mut incomplete = accounts_result.incomplete;

        // Build map of provider external ID to internal account ID
        // Use provider-specific columns (sf_id/lf_id) for mapping
        let existing_accounts = self.repository.get_accounts()?;
        let mut external_to_internal: HashMap<String, String> = HashMap::new();

        for existing in &existing_accounts {
            // Get provider-specific ID column
            let ext_id = match name {
                "simplefin" => existing.sf_id.clone(),
                "lunchflow" => existing.lf_id.clone(),
                // Demo mode: use the account name as the external ID (stable across syncs)
                "demo" => Some(existing.name.clone()),
                _ => None,
            };

            if let Some(id) = ext_id {
                external_to_internal.insert(id, existing.id.clone());
            }
        }

        // Track original account IDs for balance snapshot mapping
        let mut orig_to_ext: HashMap<String, String> = HashMap::new();
        // Up to when the provider has everything, for the accounts it still has
        let mut provider_until: HashMap<String, DateTime<Utc>> = HashMap::new();
        for account in &accounts_result.accounts {
            let ext_id = match name {
                "simplefin" => account.sf_id.clone(),
                "lunchflow" => account.lf_id.clone(),
                // Demo mode: use the account name as the external ID
                "demo" => Some(account.name.clone()),
                _ => None,
            };

            if let Some(id) = ext_id {
                let asked_the_bank = account
                    .sf_balance_date
                    .and_then(|time| DateTime::from_timestamp(time, 0))
                    .map_or(now, |time| time.min(now));
                let limit = now - Duration::days(MAX_SIMPLEFIN_DELAY_DAYS);
                provider_until.insert(id.clone(), asked_the_bank.max(limit));
                orig_to_ext.insert(account.id.clone(), id);
            }
        }

        // Check accountSettings for disabled flag on each account
        let account_settings = settings.get("accountSettings").and_then(|v| v.as_object());

        // Collect discovered accounts for dry-run/setup UI (before any filtering)
        let discovered_accounts: Vec<DiscoveredAccount> = if dry_run {
            accounts_result
                .accounts
                .iter()
                .map(|account| {
                    let provider_id = match name {
                        "simplefin" => account.sf_id.clone(),
                        "lunchflow" => account.lf_id.clone(),
                        "demo" => Some(account.name.clone()),
                        _ => None,
                    }
                    .unwrap_or_default();
                    DiscoveredAccount {
                        provider_id,
                        name: account.name.clone(),
                        institution_name: account.institution_name.clone(),
                        balance: account.balance.map(|b| b.to_string()),
                        currency: Some(account.currency.clone()),
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        // Process accounts. Upserts are collected and written over a single
        // connection below: one connection per account was the main cost of a
        // sync on encrypted databases and small hub VMs.
        let mut new_accounts = std::collections::HashSet::new();
        let mut accounts_to_upsert = Vec::new();
        for mut account in accounts_result.accounts {
            // Get external ID from provider-specific column
            let ext_id = match name {
                "simplefin" => account.sf_id.clone(),
                "lunchflow" => account.lf_id.clone(),
                // Demo mode: use the account name as the external ID
                "demo" => Some(account.name.clone()),
                _ => None,
            };
            let ext_id = ext_id.unwrap_or_default();

            // Skip disabled accounts entirely (no upsert, no balances, no transactions)
            if let Some(settings_map) = account_settings {
                if let Some(acc_settings) = settings_map.get(&ext_id) {
                    if acc_settings
                        .get("disabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                    {
                        continue;
                    }
                }
            }

            if let Some(existing_id) = external_to_internal.get(&ext_id) {
                // Existing account - update ID
                account.id = existing_id.clone();
            } else {
                // New account
                new_accounts.insert(ext_id.clone());
                external_to_internal.insert(ext_id, account.id.clone());
            }
            accounts_to_upsert.push(account);
        }
        let accounts_synced = new_accounts.len() as i64;
        if !dry_run {
            self.repository.bulk_upsert_accounts(&accounts_to_upsert)?;
        }

        // Save balance snapshots (skip disabled accounts)
        if !dry_run {
            let mut snapshots_to_insert = Vec::new();
            // The demo makes up every day again. Only the days after the last one are new.
            let mut demo_balances_until = None;
            if name == "demo" {
                for account_id in external_to_internal.values() {
                    let known = self.repository.get_balance_snapshots(Some(account_id))?;
                    let synced = known.iter().filter(|s| s.source.as_deref() == Some("sync"));
                    demo_balances_until =
                        demo_balances_until.max(synced.map(|s| s.snapshot_time.date()).max());
                }
            }
            for snapshot in accounts_result.balance_snapshots {
                if demo_balances_until.is_some_and(|until| snapshot.snapshot_time.date() <= until) {
                    continue;
                }
                if let Some(ext_id) = orig_to_ext.get(&snapshot.account_id) {
                    // Skip disabled accounts
                    if let Some(settings_map) = account_settings {
                        if let Some(acc_settings) = settings_map.get(ext_id.as_str()) {
                            if acc_settings
                                .get("disabled")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false)
                            {
                                continue;
                            }
                        }
                    }
                    if let Some(internal_id) = external_to_internal.get(ext_id) {
                        let mut updated = snapshot;
                        updated.account_id = internal_id.clone();
                        snapshots_to_insert.push(updated);
                    }
                }
            }
            let snapshots_to_insert = self.repository.new_balances(snapshots_to_insert)?;
            // One connection for all snapshots. Snapshot failures have always
            // been non-fatal and independent of each other, so if the batch
            // fails, retry one by one and let the others land (rows that
            // already landed are rejected by the primary key, so no duplicates).
            if self
                .repository
                .bulk_insert_balance_snapshots(&snapshots_to_insert)
                .is_err()
            {
                for snapshot in &snapshots_to_insert {
                    if let Err(e) = self.repository.add_balance_snapshot(snapshot) {
                        provider_warnings.push(format!("A balance couldn't be saved: {e:#}"));
                    }
                }
            }
        }

        // Holdings (opt-in per account). Not on dry runs or balances-only syncs.
        let holdings = if dry_run || balances_only {
            None
        } else {
            self.sync_holdings(provider.as_ref(), settings, &external_to_internal)
        };

        // Skip transaction fetching entirely if balances_only mode
        let (discovered, new_count, skipped_count, auto_tag_failures) = if balances_only {
            (0, 0, 0, Vec::new())
        } else {
            // Fetch transactions (excluding per-account balances-only and disabled settings)
            let ext_account_ids: Vec<String> = external_to_internal
                .keys()
                .filter(|ext_id| gets_transactions(settings, ext_id))
                .cloned()
                .collect();

            // Skip transaction fetch entirely if no accounts need transactions
            if ext_account_ids.is_empty() {
                return Ok(IntegrationSyncResult {
                    integration: name.to_string(),
                    accounts_synced,
                    transactions_synced: 0,
                    transaction_stats: TransactionStats {
                        discovered: 0,
                        new: 0,
                        skipped: 0,
                    },
                    sync_type: sync_type.to_string(),
                    start_date: start_date.format("%Y-%m-%d").to_string(),
                    end_date: end_date.format("%Y-%m-%d").to_string(),
                    lookback_days,
                    provider_warnings,
                    issues: self.sync_issues(provider_issues, &external_to_internal),
                    error: None,
                    auto_tag_failures: vec![],
                    discovered_accounts,
                    holdings,
                });
            }

            let known = |ext_id: &String| {
                let account = external_to_internal.get(ext_id)?;
                synced_until.get(account).copied()
            };
            let start_of = |ext_id: &String| start_of(external_to_internal.get(ext_id));
            let txs_result = if name == "lunchflow" {
                // It's asked for each account separately anyway.
                let mut combined = FetchTransactionsResult::default();
                for id in &ext_account_ids {
                    let ids = std::slice::from_ref(id);
                    let part = provider.get_transactions(start_of(id), end_date, ids, settings)?;
                    combined.transactions.extend(part.transactions);
                    combined.warnings.extend(part.warnings);
                    combined.issues.extend(part.issues);
                    combined.incomplete.extend(part.incomplete);
                }
                combined
            } else {
                // The same days for all accounts, from the earliest any of them needs. Not
                // for those that wouldn't get anything more now: a bank to sign in to
                // again, or an account that isn't at the provider anymore.
                let has_more = |id: &String| {
                    // One that was off for a while, for example. This happens at every sync
                    // until the bank works again, so only if it fits in one request.
                    let first = end_date - Duration::days(DAYS_PER_REQUEST - 1);
                    known(id).is_some_and(|until| provider_until[id].date_naive() > until.day)
                        && start_of(id) >= first
                };
                let limit = end_date - Duration::days(lookback_days.unwrap_or(FIRST_SYNC_DAYS));
                let there = ext_account_ids.iter();
                let there = there.filter(|id| provider_until.contains_key(*id));
                let working = there.clone().filter(|id| {
                    !incomplete.contains(*id) || new_accounts.contains(*id) || has_more(id)
                });
                let first = working.map(start_of).min();
                let first = first.or_else(|| there.map(start_of).min()).unwrap_or(limit);
                let mut result = provider.get_transactions(
                    first.max(limit),
                    end_date,
                    &ext_account_ids,
                    settings,
                )?;
                result
                    .transactions
                    .retain(|(ext_id, tx)| tx.posted_date >= start_of(ext_id));
                result
            };
            for warning in txs_result.warnings {
                // Both requests say the same about a bank that has a problem.
                if !provider_warnings.contains(&warning) {
                    provider_warnings.push(warning);
                }
            }
            provider_issues.extend(txs_result.issues);
            incomplete.extend(txs_result.incomplete);

            // Process transactions with deduplication
            let (new_count, skipped_count, auto_tag_failures) = self.process_transactions(
                name,
                txs_result.transactions,
                &external_to_internal,
                dry_run,
            )?;

            if !dry_run {
                let complete: Vec<(String, DateTime<Utc>)> = ext_account_ids
                    .iter()
                    .filter(|id| !incomplete.contains(*id))
                    // With a short lookback there can be days in between.
                    .filter(|id| known(id).is_none_or(|until| start_of(id) <= until.day))
                    .filter_map(|id| Some((external_to_internal.get(id)?, provider_until.get(id)?)))
                    .map(|(account, until)| (account.clone(), *until))
                    .collect();
                self.repository.set_synced_until(&complete)?;
            }

            let discovered = new_count + skipped_count;
            (discovered, new_count, skipped_count, auto_tag_failures)
        };

        Ok(IntegrationSyncResult {
            integration: name.to_string(),
            accounts_synced,
            transactions_synced: new_count,
            transaction_stats: TransactionStats {
                discovered,
                new: new_count,
                skipped: skipped_count,
            },
            sync_type: sync_type.to_string(),
            start_date: start_date.format("%Y-%m-%d").to_string(),
            end_date: end_date.format("%Y-%m-%d").to_string(),
            lookback_days,
            provider_warnings,
            issues: self.sync_issues(provider_issues, &external_to_internal),
            error: None,
            auto_tag_failures,
            discovered_accounts,
            holdings,
        })
    }

    /// Fetch and save holdings for accounts with `holdings: true` in their
    /// account settings (and not skipped). Returns None when no account the
    /// provider returned has holdings turned on.
    fn sync_holdings(
        &self,
        provider: &dyn DataAggregationProvider,
        settings: &serde_json::Value,
        external_to_internal: &HashMap<String, String>,
    ) -> Option<HoldingsSyncSummary> {
        let mut ext_ids: Vec<String> = holdings_enabled_accounts(settings)
            .into_iter()
            .filter(|ext| external_to_internal.contains_key(ext))
            .collect();
        if ext_ids.is_empty() {
            return None;
        }
        ext_ids.sort();
        let mut summary = HoldingsSyncSummary {
            accounts: ext_ids.len() as i64,
            ..Default::default()
        };
        let fetched = match provider.get_holdings(&ext_ids, settings) {
            Ok(f) => f,
            Err(e) => {
                summary
                    .warnings
                    .push(format!("Failed to fetch holdings: {}", e));
                return Some(summary);
            }
        };
        summary.warnings.extend(fetched.warnings);
        let today = Utc::now().date_naive();
        let keep_daily_from = today - Duration::days(HOLDINGS_DAILY_RETENTION_DAYS);
        for snapshot in &fetched.snapshots {
            let Some(account_id) = external_to_internal.get(&snapshot.provider_account_id) else {
                continue;
            };
            match self.repository.save_holdings_snapshot(
                account_id,
                today,
                snapshot,
                provider.name(),
                keep_daily_from,
            ) {
                Ok(n) => {
                    summary.saved += 1;
                    summary.positions += n as i64;
                }
                Err(e) => summary.warnings.push(format!(
                    "Failed to save holdings for account {}: {}",
                    snapshot.provider_account_id, e
                )),
            }
        }
        Some(summary)
    }

    /// Process transactions with deduplication logic
    ///
    /// Deduplication strategy:
    /// 1. Collect all provider-specific IDs (sf_id or lf_id) from incoming transactions
    /// 2. Bulk check which IDs already exist (single connection)
    /// 3. Filter to new transactions only
    /// 4. Bulk insert new transactions (single connection, single checkpoint)
    ///
    /// This approach eliminates the visibility gap between check and insert that
    /// can cause duplicate transactions when using individual connections per operation.
    fn process_transactions(
        &self,
        provider_name: &str,
        transactions: Vec<(String, crate::domain::Transaction)>,
        external_to_internal: &HashMap<String, String>,
        dry_run: bool,
    ) -> Result<(i64, i64, Vec<crate::services::tag::RuleFailure>)> {
        // 1. Map account IDs and collect provider IDs for bulk check
        let mut mapped_txs: Vec<crate::domain::Transaction> = Vec::new();
        let mut sf_ids: Vec<String> = Vec::new();
        let mut lf_ids: Vec<String> = Vec::new();

        for (ext_account_id, mut tx) in transactions {
            // Map to internal account ID
            let internal_account_id = match external_to_internal.get(&ext_account_id) {
                Some(id) => id.clone(),
                None => continue,
            };
            tx.account_id = internal_account_id;

            // Collect provider IDs for bulk check
            match provider_name {
                "simplefin" => {
                    if let Some(ref id) = tx.sf_id {
                        sf_ids.push(id.clone());
                    }
                }
                "lunchflow" => {
                    if let Some(ref id) = tx.lf_id {
                        lf_ids.push(id.clone());
                    }
                }
                _ => {}
            }
            mapped_txs.push(tx);
        }

        // 2. Bulk check for existing IDs (single connection)
        let existing: std::collections::HashSet<String> = match provider_name {
            "simplefin" => self.repository.get_existing_sf_ids(&sf_ids)?,
            "lunchflow" => self.repository.get_existing_lf_ids(&lf_ids)?,
            _ => std::collections::HashSet::new(),
        };
        // The demo has no ids, see `demo_balances_until`.
        let mut demo_until = None;
        if provider_name == "demo" {
            for account_id in external_to_internal.values() {
                let known = self.repository.get_transactions_by_account(account_id)?;
                let synced = known.iter().filter(|tx| !tx.is_manual);
                demo_until = demo_until.max(synced.map(|tx| tx.transaction_date).max());
            }
        }

        // 3. Filter to new transactions only
        let new_txs: Vec<crate::domain::Transaction> = mapped_txs
            .into_iter()
            .filter(|tx| demo_until.is_none_or(|until| tx.transaction_date > until))
            .filter(|tx| {
                let id = match provider_name {
                    "simplefin" => tx.sf_id.as_ref(),
                    "lunchflow" => tx.lf_id.as_ref(),
                    _ => None,
                };
                // Keep if no provider ID (can't check), or if ID not in existing set
                id.map(|id| !existing.contains(id)).unwrap_or(true)
            })
            .collect();

        let new_count = new_txs.len() as i64;
        let total_with_ids = (sf_ids.len() + lf_ids.len()) as i64;
        let skipped_count = total_with_ids - new_count.min(total_with_ids);

        // 4. Bulk insert (single connection, single checkpoint)
        let auto_tag_failures = if !dry_run && !new_txs.is_empty() {
            let new_tx_ids: Vec<String> = new_txs.iter().map(|tx| tx.id.clone()).collect();
            self.repository.bulk_insert_transactions(&new_txs)?;

            // Apply auto-tag rules to newly synced transactions
            // Best-effort tagging - don't fail sync if rules fail
            match self.tag_service.apply_auto_tag_rules(&new_tx_ids) {
                Ok(result) => result.failed_rules,
                Err(_) => Vec::new(), // If the whole thing fails, we just skip
            }
        } else {
            Vec::new()
        };

        Ok((new_count, skipped_count, auto_tag_failures))
    }

    /// List configured integrations
    pub fn list_integrations(&self) -> Result<Vec<IntegrationInfo>> {
        let integrations = self.repository.get_integrations()?;
        Ok(integrations
            .iter()
            .map(|i| IntegrationInfo {
                name: i.name.clone(),
                provider: i.name.clone(),
            })
            .collect())
    }

    /// Skip an integration when syncing, without disconnecting it.
    pub fn set_paused(&self, name: &str, paused: bool) -> Result<()> {
        self.repository
            .change_integration(name, |settings| settings["paused"] = paused.into())
    }

    /// What to sync for one account of an integration.
    pub fn set_account_mode(&self, name: &str, account: &str, mode: AccountMode) -> Result<()> {
        self.repository.change_integration(name, |settings| {
            let account = &mut settings["accountSettings"][account];
            account["balancesOnly"] = (mode == AccountMode::BalancesOnly).into();
            account["disabled"] = (mode == AccountMode::Disabled).into();
        })
    }

    /// Remove an integration
    pub fn remove_integration(&self, name: &str) -> Result<()> {
        if !self.repository.delete_integration(name)? {
            anyhow::bail!("Integration not found: {}", name);
        }
        Ok(())
    }

    /// Set up a new integration using the appropriate provider
    pub fn setup_integration(
        &self,
        provider_name: &str,
        options: &serde_json::Value,
    ) -> Result<()> {
        let provider = self
            .integration_providers
            .get(provider_name)
            .ok_or_else(|| anyhow::anyhow!("Unknown provider: {}", provider_name))?;

        let settings = provider.setup(options)?;
        self.repository
            .upsert_integration(provider_name, &settings)?;
        Ok(())
    }

    /// Set up SimpleFIN integration (convenience method)
    pub fn setup_simplefin(&self, setup_token: &str) -> Result<()> {
        self.setup_integration(
            "simplefin",
            &serde_json::json!({
                "setupToken": setup_token
            }),
        )
    }

    /// Set up Lunchflow integration (convenience method)
    ///
    /// # Arguments
    /// * `api_key` - The Lunchflow API key from the user's dashboard
    /// * `base_url` - Optional custom base URL for testing (None = production)
    pub fn setup_lunchflow(&self, api_key: &str, base_url: Option<&str>) -> Result<()> {
        let mut options = serde_json::json!({
            "apiKey": api_key
        });
        if let Some(url) = base_url {
            options["baseUrl"] = serde_json::json!(url);
        }
        self.setup_integration("lunchflow", &options)
    }
}

/// Whether an account of an integration isn't set to balances only, or turned off.
pub(super) fn gets_transactions(settings: &serde_json::Value, ext_id: &str) -> bool {
    let account = &settings["accountSettings"][ext_id];
    account["balancesOnly"] != true && account["disabled"] != true
}

#[derive(Debug, Serialize)]
pub struct SyncResult {
    pub results: Vec<IntegrationSyncResult>,
    pub new_accounts_without_type: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct IntegrationSyncResult {
    pub integration: String,
    pub accounts_synced: i64,
    pub transactions_synced: i64,
    pub transaction_stats: TransactionStats,
    pub sync_type: String,
    pub start_date: String,
    pub end_date: String,
    /// Custom lookback days used (if any)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lookback_days: Option<i64>,
    pub provider_warnings: Vec<String>,
    /// The same problems as `provider_warnings`, structured: what kind of
    /// problem it is (reconnect, credentials, payment, retry_later, other) and
    /// which account or bank it's about.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<SyncIssue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Auto-tag rules that failed (if any)
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub auto_tag_failures: Vec<crate::services::tag::RuleFailure>,
    /// Accounts discovered during sync (populated on dry runs for setup UI)
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub discovered_accounts: Vec<DiscoveredAccount>,
    /// Holdings fetched this sync (only when some account has holdings on)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub holdings: Option<HoldingsSyncSummary>,
}

impl IntegrationSyncResult {
    /// The result for an integration whose sync failed outright while others
    /// went ahead: nothing synced, the error, and the same as an issue.
    fn failed(name: &str, error: &anyhow::Error) -> Self {
        let message = format!("{:#}", error);
        let issue = ProviderIssue::from_error(error, message.clone(), None);
        Self {
            integration: name.to_string(),
            accounts_synced: 0,
            transactions_synced: 0,
            transaction_stats: TransactionStats {
                discovered: 0,
                new: 0,
                skipped: 0,
            },
            sync_type: "failed".to_string(),
            start_date: String::new(),
            end_date: String::new(),
            lookback_days: None,
            provider_warnings: vec![message.clone()],
            issues: vec![SyncIssue {
                kind: issue.kind,
                code: issue.code,
                message: issue.message,
                account_id: None,
                account_name: None,
                connection: None,
            }],
            error: Some(message),
            auto_tag_failures: vec![],
            discovered_accounts: vec![],
            holdings: None,
        }
    }
}

/// A provider problem from a sync, for agents to act on.
#[derive(Debug, Clone, Serialize)]
pub struct SyncIssue {
    pub kind: IssueKind,
    /// The provider's own code, e.g. "con.auth", "http.503", "status.DISCONNECTED".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub message: String,
    /// Treeline account the problem is about, when the provider says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_name: Option<String>,
    /// Bank or connection name, when the provider says.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
}

/// What a sync did with investment holdings.
#[derive(Debug, Default, Serialize)]
pub struct HoldingsSyncSummary {
    /// Accounts with holdings turned on that the provider returned
    pub accounts: i64,
    /// Accounts whose holdings were saved
    pub saved: i64,
    /// Positions saved across those accounts
    pub positions: i64,
    /// Holdings problems; these don't affect transaction freshness
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct DiscoveredAccount {
    pub provider_id: String,
    pub name: String,
    pub institution_name: Option<String>,
    pub balance: Option<String>,
    pub currency: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TransactionStats {
    pub discovered: i64,
    pub new: i64,
    pub skipped: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountMode {
    /// Balances and transactions
    Full,
    BalancesOnly,
    Disabled,
}

#[derive(Debug, Serialize)]
pub struct IntegrationInfo {
    pub name: String,
    pub provider: String,
}
