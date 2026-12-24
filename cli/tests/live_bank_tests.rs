//! Real syncs against the banks' own test accounts, through the `tl` binary.
//!
//! Ignored by default because they need the internet. Run them with:
//!
//!   cargo test -p treeline-cli --test live_bank_tests -- --ignored --nocapture
//!
//! SimpleFIN publishes a demo account anyone can use. Lunch Flow's sandbox needs
//! an API key from a free sandbox account, passed as LUNCHFLOW_SANDBOX_KEY; that
//! test is skipped without one. Neither uses anyone's real bank data.

use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;

const SIMPLEFIN_DEMO_PAGE: &str = "https://beta-bridge.simplefin.org/info/developers";
const LUNCHFLOW_SANDBOX_URL: &str = "https://staging.lunchflow.app/api/v1";

/// A Treeline folder of its own, driven through the real binary.
struct Treeline {
    dir: TempDir,
}

impl Treeline {
    fn new() -> Self {
        Self {
            dir: TempDir::new().unwrap(),
        }
    }

    fn tl(&self, args: &[&str]) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_tl"))
            .args(args)
            .env("TREELINE_DIR", self.dir.path())
            .env("TL_KEYCHAIN_SERVICE", "treeline-test")
            .env("TREELINE_DISABLE_UPDATE_CHECKS", "1")
            .env_remove("LUNCHFLOW_API_KEY")
            .env_remove("LUNCHFLOW_BASE_URL")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        // Only the subcommand is named: later arguments can be setup tokens.
        assert!(
            out.status.success(),
            "tl {} failed\n{}\n{}",
            args[0],
            stdout,
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
    }

    fn sync(&self) -> Value {
        // The same window every time: SimpleFIN's demo makes up its transactions
        // from the dates asked for, so another window has other transactions.
        let args = ["sync", "--json", "--lookback-days", "30"];
        let report: Value = serde_json::from_str(&self.tl(&args)).unwrap();
        let results = report["results"].as_array().unwrap();
        assert_eq!(results.len(), 1, "{report:#}");
        assert!(results[0]["error"].is_null(), "{report:#}");
        results[0].clone()
    }

    /// First column of the first row.
    fn number(&self, sql: &str) -> i64 {
        let out: Value = serde_json::from_str(&self.tl(&["query", sql, "--json"])).unwrap();
        out["rows"][0][0]
            .as_i64()
            .unwrap_or_else(|| panic!("not a number: {out:#}"))
    }

    /// What every provider must get right: accounts, balances and transactions
    /// arrive, and syncing again doesn't add them twice.
    fn assert_syncs_cleanly(&self) {
        let first = self.sync();
        assert!(first["accounts_synced"].as_i64().unwrap() > 0, "{first:#}");
        let new = first["transaction_stats"]["new"].as_i64().unwrap();
        assert!(new > 0, "{first:#}");

        assert!(self.number("SELECT count(*) FROM sys_accounts") > 0);
        assert!(self.number("SELECT count(*) FROM sys_balance_snapshots") > 0);
        assert_eq!(self.number("SELECT count(*) FROM sys_transactions"), new);

        let second = self.sync();
        assert_eq!(second["transaction_stats"]["new"], 0, "{second:#}");
        assert_eq!(second["transaction_stats"]["skipped"], new, "{second:#}");
        assert_eq!(self.number("SELECT count(*) FROM sys_transactions"), new);
    }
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
    treeline.assert_syncs_cleanly();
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
    treeline.assert_syncs_cleanly();
}
