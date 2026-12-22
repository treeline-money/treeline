//! Sync results carry structured issues next to provider_warnings, so agents
//! can tell "reconnect your bank" from "try again later".

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use tempfile::TempDir;
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::services::SyncService;

#[derive(Default)]
struct State {
    status_3002: String,
    tx_status_3001: u16,
}

/// Fake Lunch Flow with accounts 3001 and 3002 at "Fidelity".
fn fake_lunchflow(state: Arc<Mutex<State>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let state = state.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    return;
                }
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
                let path = target.split('?').next().unwrap_or("");
                let path = path.strip_prefix("/api/v1").unwrap_or(path);
                let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
                let (code, body) = {
                    let st = state.lock().unwrap();
                    match parts.as_slice() {
                        ["accounts"] => {
                            let acct = |id: i64, status: &str| serde_json::json!({"id": id, "name": format!("Account {id}"), "institution_name": "Fidelity", "currency": "USD", "status": status});
                            (200, serde_json::json!({"accounts": [acct(3001, "ACTIVE"), acct(3002, &st.status_3002)], "total": 2}).to_string())
                        }
                        ["accounts", _, "balance"] => (200, r#"{"balance":{"amount":10.0,"currency":"USD"}}"#.to_string()),
                        ["accounts", "3001", "transactions"] if st.tx_status_3001 != 200 => (st.tx_status_3001, r#"{"error":"x","message":"x"}"#.to_string()),
                        ["accounts", _, "transactions"] => (200, r#"{"transactions":[],"total":0}"#.to_string()),
                        _ => (404, String::new()),
                    }
                };
                let _ = write!(stream, "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    base
}

#[test]
fn sync_reports_structured_issues_with_accounts() {
    let temp = TempDir::new().unwrap();
    let repo = Arc::new(DuckDbRepository::new(&temp.path().join("treeline.duckdb"), None).unwrap());
    repo.ensure_schema().unwrap();
    let state = Arc::new(Mutex::new(State { status_3002: "ACTIVE".into(), tx_status_3001: 200 }));
    let base = fake_lunchflow(state.clone());
    let sync = SyncService::new(repo.clone(), temp.path().to_path_buf());
    sync.setup_lunchflow("test-key", Some(&base)).unwrap();

    // Clean sync: no issues, and the field is left out of the JSON.
    let r = sync.sync(Some("lunchflow"), false, false, None).unwrap();
    assert!(r.results[0].issues.is_empty());
    let json = serde_json::to_value(&r).unwrap();
    assert!(json["results"][0].get("issues").is_none());

    // The bank disconnects one account; Lunch Flow fails on the other.
    {
        let mut st = state.lock().unwrap();
        st.status_3002 = "DISCONNECTED".into();
        st.tx_status_3001 = 503;
    }
    let r = sync.sync(Some("lunchflow"), false, false, None).unwrap();
    let result = &r.results[0];
    assert_eq!(result.provider_warnings.len(), 2, "warnings unchanged: {:?}", result.provider_warnings);
    let json = serde_json::to_value(&r).unwrap();
    let issues = json["results"][0]["issues"].as_array().unwrap().clone();
    let pick = |kind: &str| issues.iter().find(|i| i["kind"] == kind).cloned().unwrap_or_else(|| panic!("no {kind} in {issues:?}"));
    let reconnect = pick("reconnect");
    assert_eq!(reconnect["code"], "status.DISCONNECTED");
    assert_eq!(reconnect["account_name"], "Account 3002");
    assert_eq!(reconnect["connection"], "Fidelity");
    assert!(reconnect["account_id"].as_str().unwrap().len() == 36);
    let retry = pick("retry_later");
    assert_eq!(retry["code"], "http.503");
    assert_eq!(retry["account_name"], "Account 3001");
    assert_eq!(issues.len(), 2);
    assert_eq!(
        issues.iter().map(|i| i["message"].as_str().unwrap().to_string()).collect::<Vec<_>>(),
        result.provider_warnings,
        "each warning has its issue"
    );
}
