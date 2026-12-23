//! An MCP `sync` through `tl serve` on a single tokio worker (like a 1-vCPU
//! Fly machine) must finish, and must not block other requests while it runs.
//!
//! Own test binary so TREELINE_DIR can point at a temp dir for the whole
//! process before anything reads it.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener as StdListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::net::TcpListener;

use treeline_cli::commands::serve::{build_app, AppState};
use treeline_core::adapters::duckdb::DuckDbRepository;
use treeline_core::services::hub::HubService;
use treeline_core::services::oauth::OAuthStore;
use treeline_core::services::SyncService;

fn fake_lunchflow(n_accounts: usize) -> String {
    let listener = StdListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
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
                let body = match parts.as_slice() {
                    ["accounts"] => serde_json::json!({
                        "accounts": (0..n_accounts).map(|i| serde_json::json!({
                            "id": 1000 + i, "name": format!("Account {i}"),
                            "institution_name": "Test Bank", "currency": "USD", "status": "ACTIVE"
                        })).collect::<Vec<_>>(),
                        "total": n_accounts
                    }),
                    ["accounts", _, "balance"] => {
                        serde_json::json!({ "balance": { "amount": 12.5, "currency": "USD" } })
                    }
                    ["accounts", id, "transactions"] => {
                        // Slow bank API: keeps the sync running long enough
                        // to probe the server mid-sync.
                        std::thread::sleep(Duration::from_secs(3));
                        let today = chrono::Utc::now().date_naive();
                        serde_json::json!({
                            "transactions": (0..5).map(|i| serde_json::json!({
                                "id": format!("tx-{id}-{i}"), "accountId": id,
                                "amount": -10.5, "currency": "USD",
                                "date": (today - chrono::Duration::days(i)).to_string(),
                                "merchant": "Shop", "description": "PURCHASE", "isPending": false
                            })).collect::<Vec<_>>(),
                            "total": 5
                        })
                    }
                    _ => serde_json::json!({}),
                };
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            });
        }
    });
    base
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn mcp_sync_does_not_block_other_requests() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().to_path_buf();
    // Safety: single test in this binary, set before any thread reads it.
    unsafe { std::env::set_var("TREELINE_DIR", &dir) };

    let base = fake_lunchflow(6);
    // Blocking HTTP clients can't be built or dropped on an async thread.
    let setup_dir = dir.clone();
    std::thread::spawn(move || {
        let repo =
            Arc::new(DuckDbRepository::new(&setup_dir.join("treeline.duckdb"), None).unwrap());
        repo.ensure_schema().unwrap();
        let sync = SyncService::new(repo.clone(), setup_dir.clone());
        sync.setup_lunchflow("test-key", Some(&base)).unwrap();
        repo.checkpoint().unwrap();
    })
    .join()
    .unwrap();

    HubService::load_or_create_token(&dir).unwrap();
    let hub_service = HubService::new(dir.clone(), "treeline.duckdb".to_string());
    let oauth = Arc::new(OAuthStore::new(dir.clone()));
    let client = oauth
        .register_client(vec!["http://localhost/cb".into()], Some("repro".into()))
        .unwrap();
    let code = oauth
        .issue_authorization_code(
            &client.client_id,
            "http://localhost/cb",
            None,
            vec!["read".into(), "write".into()],
        )
        .unwrap();
    let pair = oauth.exchange_authorization_code(&code, None).ok().unwrap();
    let access = pair.access_token.clone();

    let state = Arc::new(AppState::new(dir.clone(), hub_service, oauth));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, build_app(state)).await.unwrap();
    });

    let http = reqwest::Client::new();
    let started = Instant::now();
    let sync = tokio::spawn({
        let http = http.clone();
        let url = url.clone();
        async move {
            http.post(format!("{url}/mcp"))
                .bearer_auth(&access)
                .json(&serde_json::json!({
                    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": { "name": "sync", "arguments": {} }
                }))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
        }
    });

    // Mid-sync, the hub must still answer.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        !sync.is_finished(),
        "sync finished too fast to test anything"
    );
    let probe = Instant::now();
    let health = tokio::time::timeout(
        Duration::from_secs(2),
        http.get(format!("{url}/health")).send(),
    )
    .await
    .expect("/health blocked while a sync was running")
    .unwrap();
    assert!(health.status().is_success());
    eprintln!("/health answered mid-sync in {:?}", probe.elapsed());

    let body = tokio::time::timeout(Duration::from_secs(60), sync)
        .await
        .expect("MCP sync did not finish within 60s")
        .unwrap();
    eprintln!(
        "sync took {:?}; response: {}",
        started.elapsed(),
        &body[..body.len().min(300)]
    );
    assert!(!body.contains("\"isError\":true"), "sync errored: {body}");
    assert!(
        body.contains("lunchflow"),
        "unexpected sync response: {body}"
    );
}
