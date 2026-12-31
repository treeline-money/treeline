//! SimpleFIN API client
//!
//! Handles communication with the SimpleFIN Bridge API for account and transaction sync.

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use reqwest::blocking::Client;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

use crate::domain::{Account, BalanceSnapshot, Transaction};
use crate::ports::{IssueKind, ProviderIssue, RequestFailure};

/// SimpleFIN API client
#[derive(Debug)]
pub struct SimpleFINClient {
    client: Client,
    base_url: String,
    username: String,
    password: String,
}

/// SimpleFIN API response for accounts.
///
/// Parses both protocol versions: v1 reports problems as `errors` (display
/// strings) and the bank as `org` on each account; v2 reports `errlist`
/// (coded errors) and the bank as a `connections` entry named by the
/// account's `conn_id`. Every field is optional so either shape, or a mix,
/// parses.
#[derive(Debug, Default, Deserialize)]
pub struct AccountsResponse {
    #[serde(default)]
    pub accounts: Vec<SimpleFINAccount>,
    #[serde(default)]
    pub errors: Option<Vec<String>>,
    #[serde(default)]
    pub errlist: Option<Vec<SimpleFINError>>,
    #[serde(default)]
    pub connections: Option<Vec<SimpleFINConnection>>,
}

/// A coded error (protocol v2).
#[derive(Debug, Clone, Deserialize)]
pub struct SimpleFINError {
    pub code: String,
    #[serde(default)]
    pub msg: String,
    #[serde(default)]
    pub conn_id: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
}

/// A bank connection (protocol v2).
#[derive(Debug, Clone, Deserialize)]
pub struct SimpleFINConnection {
    pub conn_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub org_url: Option<String>,
}

impl AccountsResponse {
    fn connection(&self, conn_id: Option<&str>) -> Option<&SimpleFINConnection> {
        let id = conn_id?;
        self.connections.as_ref()?.iter().find(|c| c.conn_id == id)
    }

    /// Warnings (display strings, sanitized) and their structured issues.
    /// Coded v2 errors win when present; otherwise each v1 string is an
    /// issue of kind Other.
    pub fn problems(&self) -> (Vec<String>, Vec<ProviderIssue>) {
        let mut warnings = Vec::new();
        let mut issues = Vec::new();
        match self.errlist.as_deref() {
            Some(list) if !list.is_empty() => {
                for e in list {
                    let connection = self
                        .connection(e.conn_id.as_deref())
                        .and_then(|c| c.name.clone());
                    let message = match sanitize_message(&e.msg) {
                        m if !m.is_empty() => m,
                        _ => format!("SimpleFIN error {}", e.code),
                    };
                    warnings.push(message.clone());
                    issues.push(ProviderIssue {
                        kind: issue_kind(&e.code),
                        code: Some(e.code.clone()),
                        message,
                        provider_account_id: e.account_id.clone(),
                        connection,
                    });
                }
            }
            _ => {
                for e in self.errors.as_deref().unwrap_or_default() {
                    let message = sanitize_message(e);
                    if message.is_empty() {
                        continue;
                    }
                    warnings.push(message.clone());
                    issues.push(ProviderIssue {
                        kind: IssueKind::Other,
                        code: None,
                        message,
                        provider_account_id: None,
                        connection: None,
                    });
                }
            }
        }
        (warnings, issues)
    }

    /// The accounts something can be missing for, going by the errors.
    fn incomplete(&self) -> HashSet<String> {
        let errors = self.errlist.as_deref().unwrap_or_default();
        let unclear = match errors {
            // Those just say that some bank has a problem.
            [] => self.errors.as_ref().is_some_and(|e| !e.is_empty()),
            _ => errors.iter().any(|e| {
                let general = e.account_id.is_none() && e.conn_id.is_none();
                // Not one that only gives advice
                general && !(e.code.starts_with("gen.") && issue_kind(&e.code) == IssueKind::Other)
            }),
        };
        let accounts = self.accounts.iter();
        accounts
            .filter(|account| {
                let about_it = |e: &SimpleFINError| {
                    e.account_id.as_ref() == Some(&account.id)
                        || (e.account_id.is_none()
                            && e.conn_id.is_some()
                            && e.conn_id == account.conn_id)
                };
                unclear || errors.iter().any(about_it)
            })
            .map(|account| account.id.clone())
            .collect()
    }
}

/// What a SimpleFIN v2 error code means for the user. Unknown subcodes fall
/// back to their prefix, as the protocol asks.
pub fn issue_kind(code: &str) -> IssueKind {
    match code {
        "con.auth" => IssueKind::Reconnect,
        "gen.auth" => IssueKind::Credentials,
        "act.failed" | "act.missingdata" => IssueKind::RetryLater,
        _ => IssueKind::Other,
    }
}

/// Bridge messages are shown to users and agents: keep them to one line of
/// printable text and a sane length.
fn sanitize_message(msg: &str) -> String {
    let clean: String = msg
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() > 300 {
        format!("{}…", clean.chars().take(300).collect::<String>())
    } else {
        clean
    }
}

/// SimpleFIN account from API
#[derive(Debug, Deserialize)]
pub struct SimpleFINAccount {
    pub id: String,
    pub name: String,
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default)]
    pub balance: Option<String>,
    #[serde(rename = "available-balance", default)]
    pub available_balance: Option<String>,
    #[serde(rename = "balance-date", default)]
    pub balance_date: Option<i64>,
    #[serde(default)]
    pub org: Option<SimpleFINOrg>,
    /// Protocol v2: the connection (bank login) this account belongs to.
    #[serde(default)]
    pub conn_id: Option<String>,
    #[serde(default)]
    pub transactions: Vec<SimpleFINTransaction>,
}

fn default_currency() -> String {
    "USD".to_string()
}

/// SimpleFIN organization/institution info
#[derive(Debug, Deserialize)]
pub struct SimpleFINOrg {
    pub name: Option<String>,
    pub url: Option<String>,
    pub domain: Option<String>,
}

/// SimpleFIN transaction from API
#[derive(Debug, Deserialize)]
pub struct SimpleFINTransaction {
    pub id: String,
    pub posted: i64,
    pub amount: String,
    #[serde(default)]
    pub description: Option<String>,
    /// UNIX timestamp of actual transaction (optional, may differ from posted)
    #[serde(rename = "transacted_at", default)]
    pub transacted_at: Option<i64>,
    #[serde(default)]
    pub pending: Option<bool>,
    #[serde(default)]
    pub extra: Option<SimpleFINTransactionExtra>,
}

/// Extra transaction metadata (pass-through JSON blob)
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SimpleFINTransactionExtra {
    pub category: Option<String>,
    // Allow any additional fields to be captured
    #[serde(flatten)]
    pub other: Option<serde_json::Map<String, serde_json::Value>>,
}

/// Result of syncing accounts
#[derive(Debug)]
pub struct SyncedAccounts {
    pub accounts: Vec<Account>,
    pub balance_snapshots: Vec<BalanceSnapshot>,
    pub warnings: Vec<String>,
    pub issues: Vec<ProviderIssue>,
    pub incomplete: HashSet<String>,
}

/// Result of syncing transactions
pub struct SyncedTransactions {
    /// Tuples of (simplefin_account_id, transaction)
    pub transactions: Vec<(String, Transaction)>,
    pub warnings: Vec<String>,
    pub issues: Vec<ProviderIssue>,
    pub incomplete: HashSet<String>,
}

/// SimpleFIN recommends asking for at most this many days at once, and says that it
/// may give no more than that one day.
pub(crate) const DAYS_PER_REQUEST: i64 = 45;

/// The first and last day of each request
fn requests(start: NaiveDate, end: NaiveDate) -> Vec<(NaiveDate, NaiveDate)> {
    let mut requests = Vec::new();
    let mut first = start;
    while first <= end {
        let last = end.min(first + chrono::Duration::days(DAYS_PER_REQUEST - 1));
        requests.push((first, last));
        first = last + chrono::Duration::days(1);
    }
    requests
}

/// HTTP statuses that may mean a bridge doesn't accept `version=2`; the
/// request is retried once without it. 402 and 403 are real answers.
const VERSION_FALLBACK_STATUSES: &[u16] = &[400, 404, 406, 422];

impl SimpleFINClient {
    /// Create a new SimpleFIN client from an access URL
    pub fn new(access_url: &str) -> Result<Self> {
        // Parse and validate access URL
        let parsed = Url::parse(access_url).context("Invalid URL format")?;

        let host = parsed.host_str().unwrap_or("");
        // A made-up bank on this computer. What people use doesn't have this.
        let made_up = cfg!(debug_assertions) && host == "127.0.0.1";

        // Validate HTTPS
        if parsed.scheme() != "https" && !made_up {
            anyhow::bail!("SimpleFIN access URL must use HTTPS");
        }

        // Validate domain
        if !host.ends_with("simplefin.org") && !made_up {
            anyhow::bail!("SimpleFIN access URL must be from simplefin.org domain");
        }

        // Extract credentials
        let username = parsed.username().to_string();
        let password = parsed.password().unwrap_or("").to_string();

        if username.is_empty() || password.is_empty() {
            anyhow::bail!("SimpleFIN access URL must include credentials");
        }

        // Build base URL without credentials
        let port = parsed
            .port()
            .map_or(String::new(), |port| format!(":{port}"));
        let base_url = format!("{}://{host}{port}{}", parsed.scheme(), parsed.path());

        let client = Client::builder()
            .timeout(Duration::from_secs(120))
            .build()?;

        Ok(Self {
            client,
            base_url,
            username,
            password,
        })
    }

    /// GET `/accounts` with the given query, asking for protocol v2. If the
    /// bridge refuses the version parameter, retries once without it.
    fn fetch_accounts(&self, query: &str) -> Result<AccountsResponse> {
        let send = |url: &str| {
            self.client
                .get(url)
                .basic_auth(&self.username, Some(&self.password))
                .send()
                .map_err(|e| self.map_request_error(e))
        };
        let sep = if query.is_empty() { "?" } else { "&" };
        let mut response = send(&format!(
            "{}/accounts{}{}version=2",
            self.base_url, query, sep
        ))?;
        if VERSION_FALLBACK_STATUSES.contains(&response.status().as_u16()) {
            response = send(&format!("{}/accounts{}", self.base_url, query))?;
        }
        self.check_response_status(&response)?;
        response
            .json()
            .context("Failed to parse SimpleFIN response")
    }

    /// Get accounts from SimpleFIN
    ///
    /// `balances-only=1` asks the bridge to omit transactions: sync fetches
    /// them in a separate, date-bounded `get_transactions` call, so without it
    /// every sync downloaded the default transaction window twice.
    pub fn get_accounts(&self) -> Result<SyncedAccounts> {
        let data = self.fetch_accounts("?balances-only=1")?;

        let mut accounts = Vec::new();
        let mut balance_snapshots = Vec::new();
        let (warnings, issues) = data.problems();
        let incomplete = data.incomplete();

        for sf_account in &data.accounts {
            let account =
                self.map_account(sf_account, data.connection(sf_account.conn_id.as_deref()));

            // Create balance snapshot if balance is available
            if let Some(balance_str) = &sf_account.balance {
                if let Ok(balance) = balance_str.parse::<Decimal>() {
                    let snapshot_time = sf_account
                        .balance_date
                        .map(|ts| Utc.timestamp_opt(ts, 0).single())
                        .flatten()
                        .unwrap_or_else(Utc::now)
                        .naive_utc();

                    balance_snapshots.push(BalanceSnapshot::new(
                        &account.id,
                        balance,
                        snapshot_time,
                        "sync",
                    ));
                }
            }

            accounts.push(account);
        }

        Ok(SyncedAccounts {
            accounts,
            balance_snapshots,
            warnings,
            issues,
            incomplete,
        })
    }

    /// Get transactions from SimpleFIN, in several requests if it's for longer than
    /// what it recommends.
    pub fn get_transactions(
        &self,
        start_date: NaiveDate,
        end_date: NaiveDate,
        account_ids: Option<&[String]>,
    ) -> Result<SyncedTransactions> {
        let mut all = SyncedTransactions {
            transactions: Vec::new(),
            warnings: Vec::new(),
            issues: Vec::new(),
            incomplete: HashSet::new(),
        };
        for (first, last) in requests(start_date, end_date) {
            let part = self.request_transactions(first, last, account_ids)?;
            all.transactions.extend(part.transactions);
            all.incomplete.extend(part.incomplete);
            // Each request says the same about a bank that has a problem.
            for (warning, issue) in part.warnings.into_iter().zip(part.issues) {
                if !all.issues.contains(&issue) {
                    all.warnings.push(warning);
                    all.issues.push(issue);
                }
            }
        }
        Ok(all)
    }

    fn request_transactions(
        &self,
        start_date: NaiveDate,
        end_date: NaiveDate,
        account_ids: Option<&[String]>,
    ) -> Result<SyncedTransactions> {
        let start_ts = start_date
            .and_hms_opt(0, 0, 0)
            .map(|dt| DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc).timestamp())
            .unwrap_or(0);
        let end_ts = end_date
            .and_hms_opt(23, 59, 59)
            .map(|dt| DateTime::<Utc>::from_naive_utc_and_offset(dt, Utc).timestamp())
            .unwrap_or(0);

        let mut query = format!("?start-date={}&end-date={}", start_ts, end_ts);
        if let Some(ids) = account_ids {
            for id in ids {
                query.push_str(&format!("&account={}", id));
            }
        }

        let data = self.fetch_accounts(&query)?;
        let (warnings, issues) = data.problems();
        let incomplete = data.incomplete();

        let mut transactions = Vec::new();
        for sf_account in data.accounts {
            for sf_tx in sf_account.transactions {
                let tx = self.map_transaction(&sf_tx, &sf_account.id);
                transactions.push((sf_account.id.clone(), tx));
            }
        }

        Ok(SyncedTransactions {
            transactions,
            warnings,
            issues,
            incomplete,
        })
    }

    /// Map SimpleFIN account to domain Account
    /// The bank comes from `org` (v1) or the account's connection (v2).
    fn map_account(
        &self,
        sf_account: &SimpleFINAccount,
        connection: Option<&SimpleFINConnection>,
    ) -> Account {
        let org_name = sf_account
            .org
            .as_ref()
            .and_then(|o| o.name.clone())
            .or_else(|| connection.and_then(|c| c.name.clone()));
        let org_url = sf_account
            .org
            .as_ref()
            .and_then(|o| o.url.clone())
            .or_else(|| connection.and_then(|c| c.org_url.clone()));
        let org_domain = sf_account
            .org
            .as_ref()
            .and_then(|o| o.domain.clone())
            .or_else(|| {
                org_url
                    .as_deref()
                    .and_then(|u| Url::parse(u).ok())
                    .and_then(|u| {
                        u.host_str()
                            .map(|h| h.trim_start_matches("www.").to_string())
                    })
            });
        // Parse balance if available
        let balance = sf_account
            .balance
            .as_ref()
            .and_then(|b| b.parse::<Decimal>().ok());

        // Compute classification based on account_type
        // SimpleFIN doesn't provide account_type, so default to asset
        // Users can override in the UI after sync
        let classification = Some(Account::compute_classification(None));

        let now = Utc::now();
        Account {
            id: Uuid::new_v4().to_string(),
            name: sf_account.name.clone(),
            nickname: None,
            currency: sf_account.currency.clone(),
            account_type: None,
            classification,
            balance,
            institution_name: org_name.clone(),
            institution_url: org_url.clone(),
            institution_domain: org_domain.clone(),
            created_at: now,
            updated_at: now,
            // Manual flag
            is_manual: false,
            // SimpleFIN: Store ALL raw fields from API
            sf_id: Some(sf_account.id.clone()),
            sf_name: Some(sf_account.name.clone()),
            sf_currency: Some(sf_account.currency.clone()),
            sf_balance: sf_account.balance.clone(),
            sf_available_balance: sf_account.available_balance.clone(),
            sf_balance_date: sf_account.balance_date,
            sf_org_name: org_name,
            sf_org_url: org_url,
            sf_org_domain: org_domain,
            sf_extra: None, // SimpleFIN accounts don't have extra field
            // Lunchflow fields (not applicable)
            lf_id: None,
            lf_name: None,
            lf_institution_name: None,
            lf_institution_logo: None,
            lf_provider: None,
            lf_currency: None,
            lf_status: None,
        }
    }

    /// Map SimpleFIN transaction to domain Transaction
    fn map_transaction(&self, sf_tx: &SimpleFINTransaction, _sf_account_id: &str) -> Transaction {
        // Parse amount
        let amount = sf_tx.amount.parse::<Decimal>().unwrap_or_default();

        // Convert timestamp to date
        let posted_date = Utc
            .timestamp_opt(sf_tx.posted, 0)
            .single()
            .map(|dt| dt.naive_utc().date())
            .unwrap_or_else(|| Utc::now().naive_utc().date());

        // Extract category as tag if present
        let tags = sf_tx
            .extra
            .as_ref()
            .and_then(|e| e.category.clone())
            .map(|c| vec![c])
            .unwrap_or_default();

        // Convert extra to JSON Value for storage
        let sf_extra = sf_tx
            .extra
            .as_ref()
            .and_then(|e| serde_json::to_value(e).ok());

        let now = Utc::now();
        Transaction {
            id: Uuid::new_v4().to_string(),
            account_id: String::new(), // Will be set by sync service after mapping
            amount,
            description: sf_tx.description.clone(), // Core field mapped from sf_description
            notes: None,
            transaction_date: posted_date,
            posted_date,
            tags,
            created_at: now,
            updated_at: now,
            deleted_at: None,
            parent_transaction_id: None,
            // CSV Import tracking (not applicable)
            csv_fingerprint: None,
            csv_batch_id: None,
            // Manual flag
            is_manual: false,
            // Auto-tag tracking (starts false, set true when rules apply)
            tags_auto_applied: false,
            // SimpleFIN: Store ALL raw fields from API
            sf_id: Some(sf_tx.id.clone()),
            sf_posted: Some(sf_tx.posted),
            sf_amount: Some(sf_tx.amount.clone()),
            sf_description: sf_tx.description.clone(),
            sf_transacted_at: sf_tx.transacted_at,
            sf_pending: sf_tx.pending,
            sf_extra,
            // Lunchflow fields (not applicable)
            lf_id: None,
            lf_account_id: None,
            lf_amount: None,
            lf_currency: None,
            lf_date: None,
            lf_merchant: None,
            lf_description: None,
            lf_is_pending: None,
        }
    }

    /// Map request errors to user-friendly messages
    fn map_request_error(&self, error: reqwest::Error) -> anyhow::Error {
        if error.is_timeout() {
            RequestFailure::network(
                "timeout",
                "SimpleFIN timed out after 120 seconds; try again later",
            )
        } else if error.is_connect() {
            RequestFailure::network(
                "connect",
                "Unable to connect to SimpleFIN servers; try again later",
            )
        } else if error.is_redirect() {
            RequestFailure::network(
                "redirect",
                "SimpleFIN is having problems (it only sends Treeline in circles); try again later",
            )
        } else {
            anyhow::anyhow!("SimpleFIN request failed: {}", error)
        }
    }

    /// Check response status and return appropriate errors
    fn check_response_status(&self, response: &reqwest::blocking::Response) -> Result<()> {
        let status = response.status().as_u16();
        match status {
            200 => Ok(()),
            403 => Err(RequestFailure::http(
                status,
                "SimpleFIN rejected Treeline's access: the access token is invalid or was revoked. \
                Create a new setup token at https://bridge.simplefin.org/ and set up SimpleFIN again",
            )),
            402 => Err(RequestFailure::http(
                status,
                "SimpleFIN subscription payment required. \
                Check your account at https://bridge.simplefin.org/",
            )),
            500..=599 => Err(RequestFailure::http(
                status,
                format!("SimpleFIN is having problems (HTTP {}); try again later", status),
            )),
            _ => Err(RequestFailure::http(status, format!("SimpleFIN API error: HTTP {}", status))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_valid_access_url() {
        let url = "https://user:pass@bridge.simplefin.org/simplefin/accounts";
        let client = SimpleFINClient::new(url);
        assert!(client.is_ok());
    }

    #[test]
    fn test_reject_http_url() {
        let url = "http://user:pass@bridge.simplefin.org/simplefin/accounts";
        let result = SimpleFINClient::new(url);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("HTTPS"));
    }

    #[test]
    fn test_reject_wrong_domain() {
        let url = "https://user:pass@evil.com/simplefin/accounts";
        let result = SimpleFINClient::new(url);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("simplefin.org"));
    }

    #[test]
    fn test_reject_missing_credentials() {
        let url = "https://bridge.simplefin.org/simplefin/accounts";
        let result = SimpleFINClient::new(url);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("credentials"));
    }

    fn client_for(base: &str) -> SimpleFINClient {
        SimpleFINClient {
            client: Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
            base_url: base.to_string(),
            username: "u".into(),
            password: "p".into(),
        }
    }

    /// A one-endpoint fake bridge: `respond(query)` gives (status, body).
    /// Returns its base URL and the log of request targets.
    fn fake_bridge(
        respond: fn(&str) -> (u16, String),
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/simplefin", listener.local_addr().unwrap());
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log_t = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
                log_t.lock().unwrap().push(target.clone());
                let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
                let (code, body) = respond(query);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (base, log)
    }

    const V1_BODY: &str = r#"{"errors":["Connection to Chase may need attention"],"accounts":[{"org":{"domain":"chase.com","name":"Chase","sfin-url":"https://x"},"id":"ACT-1","name":"Checking","currency":"USD","balance":"100.00","available-balance":"100.00","balance-date":1766400000,"transactions":[]}]}"#;

    const V2_BODY: &str = r#"{"errlist":[
        {"code":"con.auth","msg":"Chase needs you to sign in again.\nVisit the bridge.","conn_id":"CON-1"},
        {"code":"act.missingdata","msg":"Some transactions are missing","account_id":"ACT-2"},
        {"code":"con.somethingnew","msg":"New kind of trouble","conn_id":"CON-1"},
        {"code":"gen.auth","msg":"Bad token"}],
      "connections":[{"conn_id":"CON-1","name":"Chase","org_id":"chase","org_url":"https://www.chase.com","sfin_url":"https://x"}],
      "accounts":[
        {"id":"ACT-1","name":"Checking","conn_id":"CON-1","currency":"USD","balance":"100.00","available-balance":"100.00","balance-date":1766400000,"transactions":[]},
        {"id":"ACT-2","name":"Savings","conn_id":"CON-1","currency":"USD","balance":"5.00","balance-date":1766400000,
         "transactions":[{"id":"T1","posted":1766300000,"amount":"-4.20","description":"COFFEE"}]}]}"#;

    #[test]
    fn v1_errors_become_issues_of_kind_other() {
        let data: AccountsResponse = serde_json::from_str(V1_BODY).unwrap();
        let (warnings, issues) = data.problems();
        assert_eq!(
            warnings,
            vec!["Connection to Chase may need attention".to_string()]
        );
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].kind, IssueKind::Other);
        assert_eq!(issues[0].code, None);
        let acct = client_for("http://x").map_account(&data.accounts[0], None);
        assert_eq!(acct.institution_name.as_deref(), Some("Chase"));
        assert_eq!(acct.institution_domain.as_deref(), Some("chase.com"));
    }

    #[test]
    fn v2_errlist_maps_codes_and_connections() {
        let data: AccountsResponse = serde_json::from_str(V2_BODY).unwrap();
        let (warnings, issues) = data.problems();
        assert_eq!(
            warnings[0], "Chase needs you to sign in again. Visit the bridge.",
            "one sanitized line"
        );
        let kinds: Vec<_> = issues.iter().map(|i| i.kind).collect();
        assert_eq!(
            kinds,
            vec![
                IssueKind::Reconnect,
                IssueKind::RetryLater,
                IssueKind::Other,
                IssueKind::Credentials
            ],
            "unknown subcodes fall back to their prefix (other)"
        );
        assert_eq!(issues[0].connection.as_deref(), Some("Chase"));
        assert_eq!(issues[0].code.as_deref(), Some("con.auth"));
        assert_eq!(issues[1].provider_account_id.as_deref(), Some("ACT-2"));
        // No org in v2: the bank comes from the account's connection.
        let c = client_for("http://x");
        let acct = c.map_account(
            &data.accounts[0],
            data.connection(data.accounts[0].conn_id.as_deref()),
        );
        assert_eq!(acct.institution_name.as_deref(), Some("Chase"));
        assert_eq!(
            acct.institution_url.as_deref(),
            Some("https://www.chase.com")
        );
        assert_eq!(acct.institution_domain.as_deref(), Some("chase.com"));
        assert_eq!(acct.sf_org_name.as_deref(), Some("Chase"));
    }

    #[test]
    fn deprecated_errors_are_ignored_when_errlist_is_present() {
        let body = r#"{"errors":["Chase needs you to sign in again."],"errlist":[{"code":"con.auth","msg":"Chase needs you to sign in again.","conn_id":"C"}],"connections":[],"accounts":[]}"#;
        let data: AccountsResponse = serde_json::from_str(body).unwrap();
        let (warnings, issues) = data.problems();
        assert_eq!((warnings.len(), issues.len()), (1, 1), "not reported twice");
        let empty: AccountsResponse =
            serde_json::from_str(r#"{"errors":null,"accounts":[]}"#).unwrap();
        assert_eq!(empty.problems().0.len(), 0);
    }

    #[test]
    fn asks_for_version_2_and_parses_it() {
        let (base, log) = fake_bridge(|q| {
            if q.contains("version=2") {
                (200, V2_BODY.to_string())
            } else {
                (500, String::new())
            }
        });
        let c = client_for(&base);
        let accounts = c.get_accounts().unwrap();
        assert_eq!(accounts.accounts.len(), 2);
        assert_eq!(accounts.issues[0].kind, IssueKind::Reconnect);
        let start = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let txs = c
            .get_transactions(start, start, Some(&["ACT-2".to_string()]))
            .unwrap();
        assert_eq!(txs.transactions.len(), 1);
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2, "one request each, no retries: {log:?}");
        assert!(
            log[0].starts_with("/simplefin/accounts?balances-only=1&version=2"),
            "{log:?}"
        );
        assert!(log[1].contains("&account=ACT-2&version=2"), "{log:?}");
    }

    #[test]
    fn falls_back_once_when_the_bridge_refuses_version_2() {
        let (base, log) = fake_bridge(|q| {
            if q.contains("version=2") {
                (400, "unsupported".into())
            } else {
                (200, V1_BODY.to_string())
            }
        });
        let accounts = client_for(&base).get_accounts().unwrap();
        assert_eq!(accounts.accounts.len(), 1);
        assert_eq!(
            accounts.warnings,
            vec!["Connection to Chase may need attention".to_string()]
        );
        let log = log.lock().unwrap();
        assert_eq!(
            log.as_slice(),
            [
                "/simplefin/accounts?balances-only=1&version=2",
                "/simplefin/accounts?balances-only=1"
            ]
        );
    }

    #[test]
    fn failures_carry_what_to_do() {
        let (base, log) = fake_bridge(|_| (403, String::new()));
        let err = client_for(&base).get_accounts().unwrap_err();
        let f = err.downcast_ref::<RequestFailure>().expect("typed failure");
        assert_eq!(
            (f.kind, f.code.as_deref()),
            (IssueKind::Credentials, Some("http.403"))
        );
        assert!(f.message.contains("set up SimpleFIN again"));
        assert_eq!(
            log.lock().unwrap().len(),
            1,
            "403 is an answer, not a version problem"
        );
        let (base, _) = fake_bridge(|_| (402, String::new()));
        let err = client_for(&base).get_accounts().unwrap_err();
        assert_eq!(
            err.downcast_ref::<RequestFailure>().unwrap().kind,
            IssueKind::Payment
        );
        let (base, _) = fake_bridge(|_| (503, String::new()));
        let err = client_for(&base).get_accounts().unwrap_err();
        assert_eq!(
            err.downcast_ref::<RequestFailure>().unwrap().kind,
            IssueKind::RetryLater
        );
    }
}

// =============================================================================
// SimpleFINProvider - implements DataAggregationProvider trait
// =============================================================================

use base64::Engine;
use serde_json::Value as JsonValue;

use crate::domain::result::Result as DomainResult;
use crate::ports::{
    DataAggregationProvider, FetchAccountsResult, FetchTransactionsResult, IntegrationProvider,
};

/// SimpleFIN data provider
///
/// Implements DataAggregationProvider and IntegrationProvider traits
/// for syncing real financial data via SimpleFIN Bridge.
pub struct SimpleFINProvider;

impl SimpleFINProvider {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SimpleFINProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl DataAggregationProvider for SimpleFINProvider {
    fn name(&self) -> &str {
        "simplefin"
    }

    fn can_get_accounts(&self) -> bool {
        true
    }

    fn can_get_transactions(&self) -> bool {
        true
    }

    fn can_get_balances(&self) -> bool {
        true
    }

    fn get_accounts(&self, settings: &JsonValue) -> DomainResult<FetchAccountsResult> {
        let access_url = settings
            .get("accessUrl")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                crate::domain::result::Error::Config(
                    "SimpleFIN accessUrl not found in settings".to_string(),
                )
            })?;

        let client = SimpleFINClient::new(access_url)
            .map_err(crate::domain::result::Error::from_provider)?;

        let synced = client
            .get_accounts()
            .map_err(crate::domain::result::Error::from_provider)?;

        Ok(FetchAccountsResult {
            accounts: synced.accounts,
            balance_snapshots: synced.balance_snapshots,
            warnings: synced.warnings,
            issues: synced.issues,
            incomplete: synced.incomplete,
        })
    }

    fn get_transactions(
        &self,
        start_date: NaiveDate,
        end_date: NaiveDate,
        account_ids: &[String],
        settings: &JsonValue,
    ) -> DomainResult<FetchTransactionsResult> {
        let access_url = settings
            .get("accessUrl")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                crate::domain::result::Error::Config(
                    "SimpleFIN accessUrl not found in settings".to_string(),
                )
            })?;

        let client = SimpleFINClient::new(access_url)
            .map_err(crate::domain::result::Error::from_provider)?;

        let ids = if account_ids.is_empty() {
            None
        } else {
            Some(account_ids)
        };
        let synced = client
            .get_transactions(start_date, end_date, ids)
            .map_err(crate::domain::result::Error::from_provider)?;

        Ok(FetchTransactionsResult {
            transactions: synced.transactions,
            warnings: synced.warnings,
            issues: synced.issues,
            incomplete: synced.incomplete,
        })
    }
}

impl IntegrationProvider for SimpleFINProvider {
    fn setup(&self, options: &JsonValue) -> DomainResult<JsonValue> {
        let setup_token = options
            .get("setupToken")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                crate::domain::result::Error::Config(
                    "SimpleFIN setupToken not found in options".to_string(),
                )
            })?;

        // Decode base64 setup token to get claim URL
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(setup_token)
            .map_err(|_| {
                crate::domain::result::Error::Config("Invalid setup token format".to_string())
            })?;

        let claim_url = String::from_utf8(decoded).map_err(|_| {
            crate::domain::result::Error::Config("Invalid setup token encoding".to_string())
        })?;

        // Claim the token to get access URL
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map_err(|e| {
                crate::domain::result::Error::Sync(format!("Failed to create HTTP client: {}", e))
            })?;

        let response = client.post(&claim_url).send().map_err(|e| {
            crate::domain::result::Error::Sync(format!("Failed to claim SimpleFIN token: {}", e))
        })?;

        if !response.status().is_success() {
            return Err(crate::domain::result::Error::Sync(
                "Failed to verify SimpleFIN token".to_string(),
            ));
        }

        let access_url = response.text().map_err(|e| {
            crate::domain::result::Error::Sync(format!("Failed to read SimpleFIN response: {}", e))
        })?;

        if access_url.is_empty() {
            return Err(crate::domain::result::Error::Sync(
                "No access URL received from SimpleFIN".to_string(),
            ));
        }

        Ok(serde_json::json!({
            "accessUrl": access_url
        }))
    }
}
