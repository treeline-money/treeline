//! Holdings command - choose which linked accounts collect investment holdings

use anyhow::{anyhow, Result};
use chrono::NaiveDate;
use clap::{Args, Subcommand};
use colored::Colorize;
use rust_decimal::Decimal;
use treeline_core::services::ClassWeight;

use super::get_context;
use crate::output::money;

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
    /// Record what a security holds, by asset class (percent; a single flag
    /// without a number means 100). Saved as a dated breakdown; older ones are
    /// kept as history.
    ///
    /// Examples:
    ///   tl holdings classify FZROX --domestic-stock
    ///   tl holdings classify "TARGET RETIREMENT 2055 TRUST" --domestic-stock 54
    ///     --international-stock 36 --domestic-bond 7 --international-bond 3
    ///     --source "401k fact sheet" --as-of 2026-09-30
    #[command(verbatim_doc_comment)]
    Classify(ClassifyArgs),
    /// Held securities with no breakdown, or one over a year old, biggest first
    Unclassified {
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args)]
pub struct ClassifyArgs {
    /// Securities: ticker, CUSIP, exact name or security_key (put them before the flags)
    securities: Vec<String>,
    /// Classify every security in this account's latest holdings
    #[arg(long)]
    account: Option<String>,
    /// Stock in your home market
    #[arg(long, value_name = "PCT")]
    domestic_stock: Option<Option<String>>,
    /// Stock outside your home market
    #[arg(long, value_name = "PCT")]
    international_stock: Option<Option<String>>,
    /// Stock, region not specified
    #[arg(long, value_name = "PCT")]
    stock: Option<Option<String>>,
    /// Bonds in your home market
    #[arg(long, value_name = "PCT")]
    domestic_bond: Option<Option<String>>,
    /// Bonds outside your home market
    #[arg(long, value_name = "PCT")]
    international_bond: Option<Option<String>>,
    /// Bond, region not specified
    #[arg(long, value_name = "PCT")]
    bond: Option<Option<String>>,
    /// Real estate in your home market
    #[arg(long, value_name = "PCT")]
    domestic_real_estate: Option<Option<String>>,
    /// Real estate outside your home market
    #[arg(long, value_name = "PCT")]
    international_real_estate: Option<Option<String>>,
    /// Real estate, region not specified
    #[arg(long, value_name = "PCT")]
    real_estate: Option<Option<String>>,
    /// Cash and money market
    #[arg(long, value_name = "PCT")]
    cash: Option<Option<String>>,
    /// Anything else (commodities, crypto, ...)
    #[arg(long, value_name = "PCT")]
    other: Option<Option<String>>,
    /// Where the numbers came from, e.g. "401k fact sheet"
    #[arg(long)]
    source: Option<String>,
    /// Date the breakdown describes (YYYY-MM-DD, default today)
    #[arg(long)]
    as_of: Option<String>,
    /// Delete every breakdown of these securities instead
    #[arg(long, conflicts_with_all = ["account", "source", "as_of"])]
    clear: bool,
    /// Output as JSON
    #[arg(long)]
    json: bool,
}

impl ClassifyArgs {
    fn breakdown(&self) -> Result<Vec<ClassWeight>> {
        let flags: [(&str, Option<&str>, &str, &Option<Option<String>>); 11] = [
            (
                "stock",
                Some("domestic"),
                "--domestic-stock",
                &self.domestic_stock,
            ),
            (
                "stock",
                Some("international"),
                "--international-stock",
                &self.international_stock,
            ),
            ("stock", None, "--stock", &self.stock),
            (
                "bond",
                Some("domestic"),
                "--domestic-bond",
                &self.domestic_bond,
            ),
            (
                "bond",
                Some("international"),
                "--international-bond",
                &self.international_bond,
            ),
            ("bond", None, "--bond", &self.bond),
            (
                "real_estate",
                Some("domestic"),
                "--domestic-real-estate",
                &self.domestic_real_estate,
            ),
            (
                "real_estate",
                Some("international"),
                "--international-real-estate",
                &self.international_real_estate,
            ),
            ("real_estate", None, "--real-estate", &self.real_estate),
            ("cash", None, "--cash", &self.cash),
            ("other", None, "--other", &self.other),
        ];
        let given: Vec<_> = flags.iter().filter(|f| f.3.is_some()).collect();
        let mut out = Vec::new();
        for (class, region, flag, value) in &given {
            let percent = match value.as_ref().and_then(|v| v.as_deref()) {
                Some(v) => v.trim_end_matches('%').parse::<Decimal>().map_err(|_| {
                    anyhow!(
                        "{} {}: the percent must be a number (put securities before the flags)",
                        flag,
                        v
                    )
                })?,
                None if given.len() == 1 => Decimal::from(100),
                None => {
                    return Err(anyhow!(
                        "{} needs a percent when more than one class is given",
                        flag
                    ))
                }
            };
            out.push(ClassWeight {
                asset_class: class.to_string(),
                region: region.map(String::from),
                percent,
            });
        }
        Ok(out)
    }
}

pub fn run(command: Option<HoldingsCommands>, json: bool) -> Result<()> {
    let ctx = get_context()?;
    let (accounts, json) = match command {
        Some(HoldingsCommands::Classify(args)) => return classify(args, json),
        Some(HoldingsCommands::Unclassified { json: j }) => return unclassified(json || j),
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
        println!(
            "No Lunch Flow accounts. Holdings come from Lunch Flow-connected investment accounts."
        );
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
        "Turn on with `tl holdings enable \"<account>\"`; holdings are saved on the next sync."
            .dimmed()
    );
    Ok(())
}

fn describe(breakdown: &[ClassWeight]) -> String {
    let rank = |p: &ClassWeight| {
        let class = treeline_core::services::ASSET_CLASSES
            .iter()
            .position(|c| *c == p.asset_class)
            .unwrap_or(99);
        let region = match p.region.as_deref() {
            Some("domestic") => 0,
            Some(_) => 1,
            None => 2,
        };
        (class, region)
    };
    let mut parts: Vec<&ClassWeight> = breakdown.iter().collect();
    parts.sort_by_key(|p| rank(p));
    parts
        .into_iter()
        .map(|p| {
            let class = p.asset_class.replace('_', " ");
            match &p.region {
                Some(r) => format!("{}% {} {}", p.percent, r, class),
                None => format!("{}% {}", p.percent, class),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn classify(args: ClassifyArgs, json: bool) -> Result<()> {
    let ctx = get_context()?;
    let json = json || args.json;
    if args.clear {
        let n = ctx
            .holdings_service
            .clear_classification(&args.securities)?;
        if json {
            println!("{}", serde_json::json!({ "deleted": n }));
        } else {
            println!("Deleted {} breakdown(s)", n);
        }
        return Ok(());
    }
    let breakdown = args.breakdown()?;
    if breakdown.is_empty() {
        return Err(anyhow!(
            "Give the asset classes, e.g. --domestic-stock 60 --domestic-bond 40 (see --help)"
        ));
    }
    let as_of = args
        .as_of
        .as_deref()
        .map(|d| {
            NaiveDate::parse_from_str(d, "%Y-%m-%d")
                .map_err(|_| anyhow!("--as-of must be YYYY-MM-DD"))
        })
        .transpose()?;
    let saved = ctx.holdings_service.classify(
        &args.securities,
        args.account.as_deref(),
        &breakdown,
        args.source.as_deref(),
        as_of,
    )?;
    if json {
        println!("{}", serde_json::to_string_pretty(&saved)?);
        return Ok(());
    }
    if let Some(first) = saved.first() {
        println!(
            "Saved {} breakdown(s) as of {}: {}",
            saved.len(),
            first.as_of,
            describe(&first.breakdown)
        );
        for s in saved.iter().take(10) {
            println!("  {}", s.name.as_deref().unwrap_or(&s.security_key));
        }
        if saved.len() > 10 {
            println!("  … and {} more", saved.len() - 10);
        }
    }
    Ok(())
}

fn unclassified(json: bool) -> Result<()> {
    let ctx = get_context()?;
    let report = ctx.holdings_service.classification_report()?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if report.by_currency.is_empty() {
        println!("Nothing held yet");
    }
    for c in &report.by_currency {
        println!(
            "{} of {} classified",
            format!("{}%", c.classified_percent).bold(),
            money(c.total_value.round_dp(2), &c.currency)
        );
    }
    let show = |title: &str, list: &[treeline_core::services::HeldSecurity]| {
        if list.is_empty() {
            return;
        }
        println!("\n{}", title.bold());
        for s in list.iter().take(25) {
            let label = match (&s.ticker, &s.name) {
                (Some(t), Some(n)) => format!("{} ({})", n, t),
                (None, Some(n)) => n.clone(),
                (Some(t), None) => t.clone(),
                (None, None) => s.security_key.clone(),
            };
            let when = s
                .allocation_as_of
                .as_deref()
                .map(|d| format!("  as of {}", d))
                .unwrap_or_default();
            println!(
                "  {:>14}  {}{}",
                money(s.value.round_dp(2), &s.currency),
                label,
                when.dimmed()
            );
        }
        if list.len() > 25 {
            println!("  … and {} more (use --json for all)", list.len() - 25);
        }
    };
    show("Unclassified", &report.unclassified);
    show("Older than a year", &report.stale);
    if !report.unclassified.is_empty() || !report.stale.is_empty() {
        println!(
            "\n{}",
            "Record a breakdown with `tl holdings classify <security> --domestic-stock 60 --domestic-bond 40`.".dimmed()
        );
    }
    Ok(())
}
