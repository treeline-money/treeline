//! Sync command - sync accounts and transactions from integrations

use anyhow::Result;
use colored::Colorize;

use super::get_context;

pub fn run(
    integration: Option<String>,
    dry_run: bool,
    json: bool,
    lookback_days: Option<i64>,
) -> Result<()> {
    let ctx = get_context()?;
    // CLI always syncs with transactions (balances_only = false)
    let result = ctx
        .sync_service
        .sync(integration.as_deref(), dry_run, false, lookback_days)?;

    // One integration failing while others synced still exits non-zero, as
    // it did when the whole sync stopped at the first failure.
    let any_failed = result.results.iter().any(|r| r.error.is_some());

    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        if any_failed {
            std::process::exit(1);
        }
        return Ok(());
    }

    if dry_run {
        println!("{}", "DRY RUN - No changes applied".yellow());
        println!();
    }

    for sync_result in &result.results {
        if let Some(error) = &sync_result.error {
            println!(
                "{} {} - {}",
                "Failed:".red(),
                sync_result.integration,
                error
            );
            if let Some(issue) = sync_result.issues.first() {
                println!(
                    "  {}",
                    what_to_do(issue.kind, &sync_result.integration).dimmed()
                );
            }
        } else {
            println!("{} {}", "Synced:".green(), sync_result.integration);
            println!("  Accounts synced: {}", sync_result.accounts_synced);
            if let Some(days) = sync_result.lookback_days {
                println!(
                    "  Syncing transactions since {} (custom {}-day lookback)",
                    sync_result.start_date, days
                );
            } else if sync_result.sync_type == "incremental" {
                println!(
                    "  Syncing transactions since {} (with 7-day overlap)",
                    sync_result.start_date
                );
            } else {
                println!(
                    "  Date range: {} to {}",
                    sync_result.start_date, sync_result.end_date
                );
            }
            println!("  Transaction breakdown:");
            println!(
                "    Discovered: {}",
                sync_result.transaction_stats.discovered
            );
            println!("    New: {}", sync_result.transaction_stats.new);
            println!(
                "    Skipped: {} (already exists)",
                sync_result.transaction_stats.skipped
            );
            if let Some(h) = &sync_result.holdings {
                println!(
                    "  Holdings: {} position(s) saved for {} of {} account(s)",
                    h.positions, h.saved, h.accounts
                );
                for w in &h.warnings {
                    println!("    {} {}", "Warning:".yellow(), w);
                }
            }
            if !sync_result.issues.is_empty() {
                println!("  {} Some data wasn't fetched:", "Warning:".yellow());
                for issue in &sync_result.issues {
                    let about = match (&issue.account_name, &issue.connection) {
                        (Some(a), _) => format!("{}: ", a),
                        (None, Some(c)) => format!("{}: ", c),
                        _ => String::new(),
                    };
                    println!("    - {}{}", about, issue.message);
                    println!(
                        "      {}",
                        what_to_do(issue.kind, &sync_result.integration).dimmed()
                    );
                }
            } else {
                for w in &sync_result.provider_warnings {
                    println!("  {} {}", "Warning:".yellow(), w);
                }
            }
            // Show auto-tag failures if any
            if !sync_result.auto_tag_failures.is_empty() {
                println!("  {} Auto-tag rule failures:", "Warning:".yellow());
                for failure in &sync_result.auto_tag_failures {
                    println!("    - {}: {}", failure.rule_name, failure.error);
                }
            }
        }
        println!();
    }

    if result.results.is_empty() {
        println!(
            "{}",
            "No integrations configured. Use 'tl setup' to add one.".yellow()
        );
    }

    if any_failed {
        std::process::exit(1);
    }
    Ok(())
}

/// One line of advice per kind of sync problem.
fn what_to_do(kind: treeline_core::ports::IssueKind, integration: &str) -> String {
    use treeline_core::ports::IssueKind;
    let provider = match integration {
        "simplefin" => "SimpleFIN Bridge (bridge.simplefin.org)",
        "lunchflow" => "the Lunch Flow dashboard (lunchflow.app)",
        other => other,
    };
    match kind {
        IssueKind::Reconnect => format!("Sign in to this bank again in {}.", provider),
        IssueKind::Credentials => format!("Set up {} again with `tl setup`.", integration),
        IssueKind::Payment => format!("Check your subscription in {}.", provider),
        IssueKind::RetryLater => "Temporary; sync again later.".to_string(),
        IssueKind::Other => "See the message above.".to_string(),
    }
}
