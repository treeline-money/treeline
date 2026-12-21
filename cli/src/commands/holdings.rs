//! Holdings command - choose which linked accounts collect investment holdings

use anyhow::Result;
use clap::Subcommand;
use colored::Colorize;

use super::get_context;

#[derive(Subcommand)]
pub enum HoldingsCommands {
    /// Collect holdings for these accounts on each sync (Lunch Flow only)
    Enable {
        /// Account names or IDs
        #[arg(required = true)]
        accounts: Vec<String>,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    /// Stop collecting holdings for these accounts (history is kept)
    Disable {
        /// Account names or IDs
        #[arg(required = true)]
        accounts: Vec<String>,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
}

pub fn run(command: Option<HoldingsCommands>, json: bool) -> Result<()> {
    let ctx = get_context()?;
    let (accounts, json) = match command {
        None => (ctx.holdings_service.list()?, json),
        Some(HoldingsCommands::Enable { accounts, json: j }) => {
            (ctx.holdings_service.set(&accounts, true)?, json || j)
        }
        Some(HoldingsCommands::Disable { accounts, json: j }) => {
            (ctx.holdings_service.set(&accounts, false)?, json || j)
        }
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&accounts)?);
        return Ok(());
    }
    if accounts.is_empty() {
        println!("No Lunch Flow accounts. Holdings come from Lunch Flow-connected investment accounts.");
        return Ok(());
    }
    println!("{}", "Holdings by account".bold());
    for a in &accounts {
        let state = if a.skipped {
            "skipped".dimmed().to_string()
        } else if a.holdings_enabled {
            "on".green().to_string()
        } else {
            "off".dimmed().to_string()
        };
        let latest = match (&a.latest_snapshot, a.positions) {
            (Some(d), Some(n)) => format!("  latest {} ({} positions)", d, n),
            _ => String::new(),
        };
        println!("  {:<4} {}{}", state, a.name, latest.dimmed());
    }
    println!(
        "\n{}",
        "Turn on with `tl holdings enable \"<account>\"`; holdings are saved on the next sync.".dimmed()
    );
    Ok(())
}
