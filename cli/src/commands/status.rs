//! Status command - show account status and summary

use anyhow::Result;
use colored::Colorize;
use comfy_table::{ContentArrangement, Table};

use super::get_context;

pub fn run(json: bool) -> Result<()> {
    let ctx = get_context()?;
    let status = ctx.status_service.get_status()?;

    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
        return Ok(());
    }

    if let Some(getting_started) = status.getting_started {
        println!("{getting_started}");
        return Ok(());
    }

    // Print summary header matching Python format
    println!("{}", "Financial Data Status".bold());
    println!();

    // Create summary table (vertical key-value pairs like Python)
    let mut table = Table::new();
    table.set_content_arrangement(ContentArrangement::Dynamic);

    table.add_row(vec!["Accounts", &status.total_accounts.to_string()]);
    table.add_row(vec!["Transactions", &status.total_transactions.to_string()]);
    table.add_row(vec![
        "Balance Snapshots",
        &status.total_snapshots.to_string(),
    ]);
    table.add_row(vec!["Integrations", &status.total_integrations.to_string()]);

    println!("{}", table);
    println!();

    // Print date range
    if let (Some(earliest), Some(latest)) = (&status.date_range.earliest, &status.date_range.latest)
    {
        println!("Date range: {} to {}", earliest, latest);
        println!();
    }

    // Print connected integrations
    if !status.integrations.is_empty() {
        println!("{}", "Connected Integrations".bold());
        for integration in &status.integrations {
            let last = integration
                .last_synced_at
                .as_deref()
                .unwrap_or("not yet recorded");
            println!("  • {} (last synced: {})", integration.name, last);
        }
    }

    if !status.stale_manual_balances.is_empty() {
        println!();
        println!("{}", "Manual balances that may be out of date".bold());
        for stale in &status.stale_manual_balances {
            match (&stale.balance_as_of, stale.days_old) {
                (Some(date), Some(days)) => {
                    println!(
                        "  • {}: last updated {} ({} days ago)",
                        stale.name, date, days
                    )
                }
                _ => println!("  • {}: no balance entered yet", stale.name),
            }
        }
    }

    Ok(())
}
