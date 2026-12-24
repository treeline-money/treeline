//! Real syncs against the banks' own test accounts, through the `tl` binary.
//!
//! Ignored by default because they need the internet. Run them with:
//!
//!   cargo test -p treeline-cli --test live_bank_tests -- --ignored --nocapture
//!
//! SimpleFIN publishes a demo account anyone can use. Lunch Flow's sandbox needs
//! an API key from a free sandbox account, passed as LUNCHFLOW_SANDBOX_KEY; that
//! test is skipped without one. Neither uses anyone's real bank data.

mod common;

use std::time::Duration;

use serde_json::Value;

use common::Treeline;

const SIMPLEFIN_DEMO_PAGE: &str = "https://beta-bridge.simplefin.org/info/developers";
const LUNCHFLOW_SANDBOX_URL: &str = "https://staging.lunchflow.app/api/v1";

/// The same window every time: SimpleFIN's demo makes up its transactions from
/// the dates asked for, so another window has other transactions.
fn sync(treeline: &Treeline) -> Value {
    let args = ["sync", "--json", "--lookback-days", "30"];
    let report: Value = serde_json::from_str(&treeline.tl(&args)).unwrap();
    let results = report["results"].as_array().unwrap();
    assert_eq!(results.len(), 1, "{report:#}");
    assert!(results[0]["error"].is_null(), "{report:#}");
    results[0].clone()
}

/// What every provider must get right: accounts, balances and transactions
/// arrive, and syncing again doesn't add them twice.
fn assert_syncs_cleanly(treeline: &Treeline) {
    let first = sync(treeline);
    assert!(first["accounts_synced"].as_i64().unwrap() > 0, "{first:#}");
    let new = first["transaction_stats"]["new"].as_i64().unwrap();
    assert!(new > 0, "{first:#}");

    assert!(treeline.number("SELECT count(*) FROM sys_accounts") > 0);
    assert!(treeline.number("SELECT count(*) FROM sys_balance_snapshots") > 0);
    let transactions = "SELECT count(*) FROM sys_transactions";
    assert_eq!(treeline.number(transactions), new);

    let second = sync(treeline);
    assert_eq!(second["transaction_stats"]["new"], 0, "{second:#}");
    assert_eq!(second["transaction_stats"]["skipped"], new, "{second:#}");
    assert_eq!(treeline.number(transactions), new);
}

/// The demo page issues a new single-use setup token on every load.
fn simplefin_demo_token() -> String {
    let http = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let page = (1..=3)
        .find_map(|attempt| {
            let page = http
                .get(SIMPLEFIN_DEMO_PAGE)
                .send()
                .and_then(|r| r.error_for_status())
                .and_then(|r| r.text());
            match page {
                Ok(page) => Some(page),
                Err(e) => {
                    eprintln!("attempt {attempt}: {e}");
                    std::thread::sleep(Duration::from_secs(5 * attempt));
                    None
                }
            }
        })
        .expect("SimpleFIN's demo page is unreachable");

    // Tokens are base64 of "https://…", which always starts with "aHR0cHM6".
    page.split(|c: char| !c.is_ascii_alphanumeric() && !"+/=".contains(c))
        .find(|word| word.starts_with("aHR0cHM6") && word.len() > 60)
        .expect("SimpleFIN's demo page no longer shows a setup token")
        .to_string()
}

#[test]
#[ignore = "needs the internet"]
fn simplefin_demo_account_syncs() {
    let treeline = Treeline::new();
    treeline.tl(&["setup", "simplefin", &simplefin_demo_token()]);
    assert_syncs_cleanly(&treeline);
}

#[test]
#[ignore = "needs the internet and LUNCHFLOW_SANDBOX_KEY"]
fn lunchflow_sandbox_syncs() {
    let key = std::env::var("LUNCHFLOW_SANDBOX_KEY").unwrap_or_default();
    if key.is_empty() {
        println!("SKIPPED: LUNCHFLOW_SANDBOX_KEY isn't set");
        return;
    }
    let treeline = Treeline::new();
    treeline.tl(&[
        "setup",
        "lunchflow",
        &key,
        "--base-url",
        LUNCHFLOW_SANDBOX_URL,
    ]);
    assert_syncs_cleanly(&treeline);
}
