//! Two devices sharing data through a hub, with every part a real `tl` process:
//! `tl serve`, linking with the device code, then pushing and pulling.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::Treeline;
use serde_json::{json, Value};
use treeline_core::services::hub_client::{WatchEvent, WatchObserver, WatchOptions};
use treeline_core::services::{BackupService, EncryptionService, HubClient};
use treeline_core::TreelineContext;

const MASTER_TOKEN: &str = "test-master-token-for-the-hub-sync-tests";
const CSV: &str = "Date,Amount,Description\n\
                   2026-04-01,-85.50,Whole Foods Market\n\
                   2026-04-02,-12.99,Netflix Subscription\n\
                   2026-04-03,2500.00,Payroll Deposit\n";

/// A running process, stopped when the test ends however it ends.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Hub {
    url: String,
    http: reqwest::blocking::Client,
    _process: Running,
    _data: Treeline,
}

impl Hub {
    fn start() -> Self {
        Self::start_with(&[])
    }

    fn start_with(options: &[&str]) -> Self {
        let data = Treeline::new();
        // The hub picks its port itself. One that's free now may be taken by
        // another test by the time the hub asks for it.
        let mut process = data
            .command(&[&["serve", "--port", "0"], options].concat())
            .env("TL_HUB_TOKEN", MASTER_TOKEN)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut log = BufReader::new(process.stderr.take().unwrap()).lines();
        let mut said = Vec::new();
        let url = log
            .by_ref()
            .map(|line| line.unwrap())
            .inspect(|line| said.push(line.clone()))
            .find_map(|line| Some(line.split_once("starting on ")?.1.to_string()));
        let url = url.unwrap_or_else(|| panic!("the hub didn't start: {said:?}"));
        // Keep reading so the hub never blocks on a full pipe.
        std::thread::spawn(move || log.for_each(drop));
        let hub = Self {
            url,
            http: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()
                .unwrap(),
            _process: Running(process),
            _data: data,
        };

        let health = format!("{}/health", hub.url);
        let deadline = Instant::now() + Duration::from_secs(60);
        while !hub
            .http
            .get(&health)
            .send()
            .is_ok_and(|r| r.status().is_success())
        {
            assert!(Instant::now() < deadline, "the hub didn't start");
            std::thread::sleep(Duration::from_millis(100));
        }
        hub
    }

    /// Link a device, approving it the way its owner does in the browser.
    fn link(&self, device: &Treeline, name: &str) {
        let mut link = Running(
            device
                .command(&["hub", "link", "--url", &self.url, "--name", name])
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut output = BufReader::new(link.0.stderr.take().unwrap()).lines();
        let user_code = output
            .by_ref()
            .map(|line| line.unwrap())
            .find_map(|line| Some(line.split_once("user_code=")?.1.trim().to_string()))
            .expect("no sign-in link was printed");

        let approved = self
            .http
            .post(format!("{}/authorize", self.url))
            .form(&[
                ("user_code", user_code.as_str()),
                ("hub_token", MASTER_TOKEN),
                ("client_name", name),
            ])
            .send()
            .unwrap();
        assert!(approved.status().is_success(), "{}", approved.status());

        // Keep reading so the process never blocks on a full pipe.
        let rest: Vec<String> = output.map(|line| line.unwrap()).collect();
        assert!(link.0.wait().unwrap().success(), "{}", rest.join("\n"));
    }

    /// Connect an AI, the way its owner does in the browser. Returns how to call a tool.
    fn connect_ai(&self) -> impl Fn(&str, Value) -> Value + '_ {
        let ask = self.connect_ai_that_may("read write");
        move |tool, args| answer(&ask(tool, args))
    }

    fn connect_ai_that_may(&self, scope: &str) -> impl Fn(&str, Value) -> Value + '_ {
        let post = |path: &str| self.http.post(format!("{}{path}", self.url));
        let back = "http://localhost/cb";
        let client = json!({"redirect_uris": [back], "client_name": "AI"});
        let client: Value = post("/register")
            .json(&client)
            .send()
            .unwrap()
            .json()
            .unwrap();
        let id = client["client_id"].as_str().unwrap();
        // The example from RFC 7636
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let approved = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
            .post(format!("{}/authorize", self.url))
            .form(&[
                ("hub_token", MASTER_TOKEN),
                ("redirect_uri", back),
                ("state", "s"),
                (
                    "code_challenge",
                    "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
                ),
                ("code_challenge_method", "S256"),
                ("client_id", id),
                ("scope", scope),
            ])
            .send()
            .unwrap();
        let to = approved.headers()["location"].to_str().unwrap();
        let (_, code) = to.split_once("code=").unwrap();
        let code = code.split('&').next().unwrap();
        let token = post("/token").form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", verifier),
            ("redirect_uri", back),
            ("client_id", id),
        ]);
        let token: Value = token.send().unwrap().json().unwrap();
        let token = token["access_token"].as_str().unwrap().to_string();
        move |tool, args| {
            let said = self.http.post(format!("{}/mcp", self.url));
            let said = said.bearer_auth(&token).json(&call(tool, args)).send();
            said.unwrap().json().unwrap()
        }
    }
}

fn tag(device: &Treeline, description: &str, tag: &str) {
    let id = device.value(&format!(
        "SELECT transaction_id::VARCHAR FROM sys_transactions WHERE description = '{description}'"
    ));
    device.tl(&["tag", tag, "--ids", id.as_str().unwrap()]);
}

fn tags(device: &Treeline, description: &str) -> String {
    let tags = device.value(&format!(
        "SELECT coalesce(array_to_string(tags, ','), '') FROM sys_transactions
         WHERE description = '{description}'"
    ));
    tags.as_str().unwrap().to_string()
}

/// A hub with a laptop that has imported and pushed a few transactions, and a
/// second computer that has pulled them.
fn hub_with_two_devices() -> (Hub, Treeline, Treeline) {
    two_devices_with(Hub::start())
}

fn two_devices_with(hub: Hub) -> (Hub, Treeline, Treeline) {
    let laptop = Treeline::new();
    let csv = laptop.path().join("checking.csv");
    std::fs::write(&csv, CSV).unwrap();
    laptop.tl(&[
        "import",
        csv.to_str().unwrap(),
        "--account",
        "Checking",
        "--create-if-not-exists",
    ]);
    hub.link(&laptop, "laptop");
    laptop.tl(&["hub", "push"]);

    let desktop = Treeline::new();
    hub.link(&desktop, "desktop");
    desktop.tl(&["hub", "pull"]);
    assert_eq!(desktop.number("SELECT count(*) FROM sys_transactions"), 3);

    (hub, laptop, desktop)
}

#[test]
fn changes_on_one_device_reach_the_other() {
    let (_hub, laptop, desktop) = hub_with_two_devices();

    tag(&desktop, "Whole Foods Market", "groceries");
    desktop.tl(&["hub", "push"]);
    laptop.tl(&["hub", "pull"]);

    assert_eq!(tags(&laptop, "Whole Foods Market"), "groceries");
    assert_eq!(laptop.number("SELECT count(*) FROM sys_transactions"), 3);
}

#[test]
fn different_changes_on_both_devices_are_merged() {
    let (_hub, laptop, desktop) = hub_with_two_devices();

    tag(&laptop, "Whole Foods Market", "groceries");
    tag(&desktop, "Netflix Subscription", "streaming");
    laptop.tl(&["hub", "push"]);
    desktop.tl(&["hub", "push"]);
    laptop.tl(&["hub", "pull"]);

    for device in [&laptop, &desktop] {
        assert_eq!(tags(device, "Whole Foods Market"), "groceries");
        assert_eq!(tags(device, "Netflix Subscription"), "streaming");
        assert_eq!(device.number("SELECT count(*) FROM sys_transactions"), 3);
    }
}

/// AIs write queries like these when they forget a condition. Without a limit, the system
/// ends the whole hub.
#[test]
fn a_question_that_needs_too_much_memory_doesnt_stop_the_hub() {
    let hub = Hub::start_with(&["--memory-limit", "300MB"]);
    let (hub, ..) = two_devices_with(hub);
    let ask = hub.connect_ai_that_may("read");
    let count = || ask("query", json!({"sql": "SELECT count(*) FROM transactions"}));
    assert_eq!(answer(&count())["rows"], json!([[3]]));

    let mut too_much = vec!["SELECT max(l) FROM (SELECT list(i) AS l FROM range(1000000000) t(i))"];
    // What DuckDB doesn't count. Only on Linux, the hub sees how much that is.
    if cfg!(target_os = "linux") {
        too_much.extend([
            "SELECT i, repeat('x', 200) AS text FROM range(50000000) t(i)",
            "SELECT string_agg(repeat('x', 1000), ',') FROM range(3000000)",
        ]);
    }
    for sql in too_much {
        let said = ask("query", json!({ "sql": sql }));
        assert_eq!(said["result"]["isError"], true, "{sql}");
        let text = said["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("more memory") && text.contains("300 MB"),
            "{sql}: {text}"
        );
        assert_eq!(answer(&count())["rows"], json!([[3]]));
    }
    // Other mistakes are still explained.
    let said = ask("query", json!({"sql": "SELECT nothing FROM transactions"}));
    assert!(said.to_string().contains("nothing"), "{said}");
}

#[test]
fn a_memory_limit_that_isnt_one_is_refused() {
    let out = Treeline::new().try_tl(&["serve", "--port", "0", "--memory-limit", "lots"]);
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(said.contains("500MB"), "{said}");
}

/// Whatever fails for lack of space, the next try gets both sides' changes together.
#[cfg(unix)]
#[test]
fn a_full_disk_loses_nothing_when_syncing_with_the_hub() {
    let (_hub, laptop, desktop) = hub_with_two_devices();
    let size = std::fs::metadata(desktop.path().join("treeline.duckdb"))
        .unwrap()
        .len();
    let mut failed = 0;
    // The parts of a sync write files of different sizes, so each limit stops another one.
    for part in 1..=15 {
        let limit = size * part / 10;
        let (left, right) = (format!("l{part}"), format!("d{part}"));
        tag(&laptop, "Whole Foods Market", &left);
        laptop.tl(&["hub", "push"]);
        tag(&desktop, "Netflix Subscription", &right);

        let out = desktop.on_a_full_disk(limit, &["hub", "push"]);
        failed += !out.status.success() as usize;
        // It works with more space, so nobody has to choose.
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!said.contains("doesn't work"), "{part} of 10: {said}");
        assert!(
            tags(&desktop, "Netflix Subscription").contains(&right),
            "the desktop's change is gone, {part} of 10: {out:?}"
        );
        desktop.tl(&["hub", "push"]);
        assert!(
            tags(&desktop, "Whole Foods Market").contains(&left),
            "the laptop's change is gone, {part} of 10: {out:?}"
        );

        let out = laptop.on_a_full_disk(limit, &["hub", "pull"]);
        failed += !out.status.success() as usize;
        laptop.tl(&["hub", "pull"]);
        for device in [&laptop, &desktop] {
            assert!(tags(device, "Whole Foods Market").contains(&left));
            assert!(tags(device, "Netflix Subscription").contains(&right));
            assert_eq!(device.number("SELECT count(*) FROM sys_transactions"), 3);
        }
    }
    assert!(failed > 0, "the limit did nothing");
}

/// What a bank sync adds: the same transaction, but with an id of its own.
fn sync_with_bank(device: &Treeline, sf_id: &str, day: &str) {
    device.tl(&[
        "query",
        "--allow-writes",
        &format!(
            "INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date, tags, sf_id, created_at, updated_at)
             SELECT uuid()::VARCHAR, account_id, -12.5, 'Bakery {sf_id}', '{day}', '{day}', [], '{sf_id}', now()::TIMESTAMP, now()::TIMESTAMP
             FROM sys_accounts LIMIT 1"
        ),
    ]);
}

#[test]
fn a_transaction_both_devices_got_from_the_bank_is_there_once() {
    let (_hub, laptop, desktop) = hub_with_two_devices();
    for device in [&laptop, &desktop] {
        sync_with_bank(device, "TRN-1", "2026-05-04");
    }
    sync_with_bank(&desktop, "TRN-2", "2026-05-05");
    tag(&laptop, "Bakery TRN-1", "food");

    laptop.tl(&["hub", "push"]);
    desktop.tl(&["hub", "push"]);
    laptop.tl(&["hub", "pull"]);
    for device in [&laptop, &desktop] {
        assert_eq!(
            device.number("SELECT count(*) FROM sys_transactions WHERE sf_id = 'TRN-1'"),
            1
        );
        assert_eq!(device.number("SELECT count(*) FROM sys_transactions"), 5);
        assert_eq!(tags(device, "Bakery TRN-1"), "food");
    }
}

#[test]
fn conflicting_changes_wait_for_a_decision() {
    let (_hub, laptop, desktop) = hub_with_two_devices();

    tag(&laptop, "Whole Foods Market", "groceries");
    tag(&desktop, "Whole Foods Market", "household");
    laptop.tl(&["hub", "push"]);
    desktop.try_tl(&["hub", "push"]);
    assert_eq!(
        tags(&desktop, "Whole Foods Market"),
        "household",
        "a conflict must not overwrite this device's change"
    );

    desktop.tl(&["hub", "resolve", "local"]);
    laptop.tl(&["hub", "pull"]);
    for device in [&laptop, &desktop] {
        assert_eq!(tags(device, "Whole Foods Market"), "household");
    }
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| panic!("not JSON: {text}"))
}

/// Each side adds a row that's fine by itself, but the table doesn't allow both. No next
/// try changes that. The laptop's is on the hub already.
struct Clash {
    hub: Hub,
    laptop: Treeline,
    desktop: Treeline,
}

impl Clash {
    fn new() -> Self {
        let (hub, laptop, desktop) = hub_with_two_devices();
        let table = "CREATE TABLE days (id VARCHAR PRIMARY KEY, day DATE UNIQUE)";
        laptop.tl(&["query", "--allow-writes", table]);
        laptop.tl(&["hub", "push"]);
        desktop.tl(&["hub", "pull"]);
        let clash = Self {
            hub,
            laptop,
            desktop,
        };
        clash.add("2026-05-01");
        clash
    }

    fn add(&self, day: &str) {
        for (device, name) in [(&self.laptop, "laptop"), (&self.desktop, "desktop")] {
            let row = format!("INSERT INTO days VALUES ('{name} {day}', '{day}')");
            device.tl(&["query", "--allow-writes", &row]);
        }
        self.laptop.tl(&["hub", "push"]);
    }

    /// Whose rows a device has, the oldest first
    fn rows(device: &Treeline) -> String {
        let rows = device.value("SELECT string_agg(id, ', ' ORDER BY day) FROM days");
        rows.as_str().unwrap_or_default().to_string()
    }

    /// Both have this, and from here on it merges again.
    fn both_have(&self, rows: &str) {
        self.laptop.tl(&["hub", "pull"]);
        for device in [&self.laptop, &self.desktop] {
            assert_eq!(Self::rows(device), rows);
        }
        let new = format!("after {}", rows.len());
        tag(&self.laptop, "Whole Foods Market", &new);
        self.laptop.tl(&["hub", "push"]);
        tag(&self.desktop, "Payroll Deposit", &new);
        self.desktop.tl(&["hub", "push"]);
        self.laptop.tl(&["hub", "pull"]);
        for device in [&self.laptop, &self.desktop] {
            assert!(tags(device, "Whole Foods Market").contains(&new));
            assert!(tags(device, "Payroll Deposit").contains(&new));
            assert_eq!(Self::rows(device), rows);
        }
    }
}

#[test]
fn when_merging_cant_work_keeping_one_side_does() {
    let clash = Clash::new();
    let desktop = &clash.desktop;
    tag(desktop, "Netflix Subscription", "mine");
    // Nothing changes, however often it's tried.
    for args in [
        &["hub", "push", "--json"][..],
        &["hub", "resolve", "hub", "--json"],
        &["hub", "push", "--json"],
    ] {
        assert_eq!(json(&desktop.tl(args))["status"], "cant_merge");
    }
    assert_eq!(Clash::rows(desktop), "desktop 2026-05-01");
    assert_eq!(tags(desktop, "Netflix Subscription"), "mine");
    let choice = &json(&desktop.tl(&["hub", "conflicts", "--json"]))["whole_choice"];
    assert_eq!(choice["synced_before"], true);
    assert_eq!(choice["local"]["changes"], 2);
    assert_eq!(choice["hub"]["changes"], 1);

    desktop.tl(&["hub", "resolve", "local", "--replace"]);
    clash.both_have("desktop 2026-05-01");
    assert_eq!(tags(&clash.laptop, "Netflix Subscription"), "mine");

    clash.add("2026-05-02");
    desktop.tl(&["hub", "resolve", "hub", "--replace"]);
    clash.both_have("desktop 2026-05-01, laptop 2026-05-02");
}

fn backup(device: &Treeline) -> String {
    let made = json(&device.tl(&["backup", "create", "--json"]));
    made["name"].as_str().unwrap().to_string()
}

#[test]
fn a_backup_can_be_restored_here_and_on_the_hub() {
    let clash = Clash::new();
    let desktop = &clash.desktop;
    desktop.tl(&["hub", "resolve", "local", "--replace"]);
    let before = backup(desktop);
    clash.add("2026-05-02");
    clash.add("2026-05-03");
    assert_eq!(
        json(&desktop.tl(&["hub", "push", "--json"]))["status"],
        "cant_merge"
    );

    let missing = desktop.try_tl(&["hub", "resolve", "--backup", "treeline-no.zip"]);
    assert!(!missing.status.success());
    assert!(Clash::rows(desktop).ends_with("desktop 2026-05-03"));

    desktop.tl(&["hub", "resolve", "--backup", &before]);
    clash.both_have("desktop 2026-05-01");
}

/// The hub couldn't open it. (Without `tl encrypt`: that saves the password in the Mac's
/// keychain, and macOS asks whoever is at this computer whether that's all right.)
#[test]
fn a_backup_with_another_password_isnt_sent_to_the_hub() {
    let clash = Clash::new();
    let desktop = &clash.desktop;
    let other = Treeline::new();
    other.tl(&["status"]);
    let (dir, database) = (other.path().to_path_buf(), "treeline.duckdb".to_string());
    let password = EncryptionService::new(dir.clone(), dir.join(&database));
    let backups = BackupService::new(dir, database);
    password.encrypt("something else", &backups).unwrap();
    let made = backups.create(None).unwrap().name;
    std::fs::create_dir_all(desktop.path().join("backups")).unwrap();
    let [from, to] = [&other, desktop].map(|d| d.path().join("backups").join(&made));
    std::fs::copy(from, to).unwrap();

    let out = desktop.try_tl(&["hub", "resolve", "--backup", &made]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(said.contains("a different password"), "{said}");
    assert_eq!(Clash::rows(desktop), "desktop 2026-05-01");
}

/// Ask `tl mcp` on this computer.
fn ask(device: &Treeline, tool: &str, args: Value) -> Value {
    let mut mcp = device
        .command(&["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(mcp.stdin.take().unwrap(), "{}", call(tool, args)).unwrap();
    let out = mcp.wait_with_output().unwrap();
    answer(&json(&String::from_utf8_lossy(&out.stdout)))
}

fn call(tool: &str, args: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
           "params": {"name": tool, "arguments": args}})
}

fn answer(said: &Value) -> Value {
    let text = said["result"]["content"][0]["text"].as_str().unwrap();
    match said["result"]["isError"].as_bool() {
        Some(true) => json!({ "error": text }),
        _ => json(text),
    }
}

#[test]
fn an_ai_on_this_computer_can_settle_it() {
    let clash = Clash::new();
    let desktop = &clash.desktop;
    let waiting = &ask(desktop, "hub_conflicts", json!({}))["waiting"][0];
    assert_eq!(waiting["device_has"]["changes"], 1);
    // It has to say that it knows what it does.
    let refused = ask(desktop, "hub_resolve", json!({"keep": "device"}));
    assert!(refused["error"].as_str().unwrap().contains("replace"));
    assert_eq!(Clash::rows(desktop), "desktop 2026-05-01");

    let done = ask(
        desktop,
        "hub_resolve",
        json!({"keep": "device", "replace": true}),
    );
    assert_eq!(done["status"], "done");
    clash.both_have("desktop 2026-05-01");
    assert_eq!(
        ask(desktop, "hub_conflicts", json!({})),
        json!({"waiting": []})
    );

    // The usual kind: the same thing changed on both.
    tag(&clash.laptop, "Netflix Subscription", "fun");
    clash.laptop.tl(&["hub", "push"]);
    tag(desktop, "Netflix Subscription", "movies");
    let waiting = &ask(desktop, "hub_conflicts", json!({}))["waiting"][0];
    assert_eq!(waiting["conflicts_in_all"], 1);
    ask(desktop, "hub_resolve", json!({"keep": "hub"}));
    assert_eq!(tags(desktop, "Netflix Subscription"), "fun");
}

/// Somebody who only talks to the hub can help a computer that's stuck.
#[test]
fn an_ai_on_the_hub_can_settle_it() {
    let clash = Clash::new();
    let (hub, desktop) = (&clash.hub, &clash.desktop);
    let before = backup(desktop);
    let ai = hub.connect_ai();
    let waits = || {
        ai("hub_conflicts", json!({}))["waiting"]
            .as_array()
            .unwrap()
            .len()
            == 1
    };
    assert!(!waits());
    assert_eq!(ai("status", json!({}))["devices_not_syncing"], Value::Null);

    let watching = watch(desktop);
    wait_until("the hub knows", waits);
    let status = ai("status", json!({}));
    assert_eq!(status["devices_not_syncing"]["devices"], json!(["desktop"]));
    let waiting = &ai("hub_conflicts", json!({}))["waiting"][0];
    assert_eq!(waiting["hub_has"]["changes"], 1);
    assert_eq!(waiting["backups"][0]["name"], before);

    let refused = ai("hub_resolve", json!({"keep": "hub"}));
    assert!(refused["error"].as_str().unwrap().contains("replace"));
    let said = ai("hub_resolve", json!({"keep": "device", "replace": true}));
    assert_eq!(said["status"], "waiting_for_device");
    wait_until("the device did it", || !waits());
    clash.laptop.tl(&["hub", "pull"]);
    assert_eq!(Clash::rows(&clash.laptop), "desktop 2026-05-01");

    // Changed at the hub after that: whoever decided didn't know about it.
    // Both change before either one syncs, however slow this computer is.
    drop(watching);
    clash.add("2026-05-02");
    let watching = watch(desktop);
    wait_until("it's stuck again", waits);
    ai("hub_resolve", json!({"keep": "device", "replace": true}));
    let new = "INSERT INTO days VALUES ('hub 2026-06-01', '2026-06-01')";
    ai("query_write", json!({"sql": new}));
    wait_until("it's asked again", || {
        let waiting = &ai("hub_conflicts", json!({}))["waiting"][0];
        waiting["decided"] == Value::Null && waiting["hub_has"]["changes"] == 2
    });
    let rows = ai("query", json!({"sql": "SELECT id FROM days ORDER BY day"}));
    assert!(rows.to_string().contains("hub 2026-06-01"), "{rows}");

    ai("hub_resolve", json!({"backup": before}));
    wait_until("the device did it", || !waits());
    clash.laptop.tl(&["hub", "pull"]);
    assert_eq!(Clash::rows(&clash.laptop), "desktop 2026-05-01");
    assert_eq!(tags(&clash.laptop, "Whole Foods Market"), "");

    // The usual kind
    drop(watching);
    tag(&clash.laptop, "Netflix Subscription", "fun");
    clash.laptop.tl(&["hub", "push"]);
    tag(desktop, "Netflix Subscription", "movies");
    let _watch = watch(desktop);
    wait_until("it's stuck once more", waits);
    ai("hub_resolve", json!({"keep": "device"}));
    wait_until("the device did it", || !waits());
    clash.laptop.tl(&["hub", "pull"]);
    assert_eq!(tags(&clash.laptop, "Netflix Subscription"), "movies");
}

/// A computer that has data of its own and has never used the hub.
fn linked_with_own_data(hub: &Hub) -> Treeline {
    let device = Treeline::new();
    let csv = device.path().join("savings.csv");
    std::fs::write(&csv, "Date,Amount,Description\n2026-05-01,10.00,Interest\n").unwrap();
    device.tl(&[
        "import",
        csv.to_str().unwrap(),
        "--account",
        "Savings",
        "--create-if-not-exists",
    ]);
    hub.link(&device, "own data");
    device
}

fn transactions(device: &Treeline) -> i64 {
    device.number("SELECT count(*) FROM sys_transactions")
}

#[test]
fn a_new_computer_never_replaces_the_hubs_data() {
    let (hub, laptop, _desktop) = hub_with_two_devices();

    let empty = Treeline::new();
    empty.tl(&["status"]);
    hub.link(&empty, "empty");
    let own_data = linked_with_own_data(&hub);

    for device in [&empty, &own_data] {
        let out = device.try_tl(&["hub", "push", "--json"]);
        assert!(String::from_utf8_lossy(&out.stdout).contains("no_base_snapshot"));
    }
    laptop.tl(&["hub", "pull"]);
    assert_eq!(transactions(&laptop), 3);
    assert_eq!(transactions(&own_data), 1);
}

/// Pulling replaces everything. What isn't on the hub yet would be gone.
#[test]
fn pulling_doesnt_drop_what_the_hub_hasnt_got() {
    let (_hub, laptop, desktop) = hub_with_two_devices();
    tag(&desktop, "Netflix Subscription", "streaming");
    desktop.tl(&["hub", "push"]);
    let backups = || {
        json(&laptop.tl(&["backup", "list", "--json"]))
            .as_array()
            .map_or(0, Vec::len)
    };
    let before = backups();

    tag(&laptop, "Whole Foods Market", "groceries");
    let out = laptop.try_tl(&["hub", "pull", "--json"]);
    assert!(!out.status.success());
    let said = json(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(said["status"], "unsynced_changes");
    let out = laptop.try_tl(&["hub", "pull"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("tl hub push"), "{said}");
    assert_eq!(tags(&laptop, "Whole Foods Market"), "groceries");
    assert_eq!(tags(&laptop, "Netflix Subscription"), "");
    // Only the last 20 are kept, so trying again and again would push out the others.
    assert_eq!(backups(), before);

    // Dropping them on purpose
    laptop.tl(&["hub", "pull", "--force"]);
    assert_eq!(backups(), before + 1);
    assert_eq!(tags(&laptop, "Whole Foods Market"), "");
    assert_eq!(tags(&laptop, "Netflix Subscription"), "streaming");

    // And keeping them
    tag(&laptop, "Whole Foods Market", "groceries");
    tag(&desktop, "Payroll Deposit", "pay");
    desktop.tl(&["hub", "push"]);
    laptop.tl(&["hub", "push"]);
    assert_eq!(tags(&laptop, "Whole Foods Market"), "groceries");
    assert_eq!(tags(&laptop, "Payroll Deposit"), "pay");
    laptop.tl(&["hub", "pull"]);

    // Something without any rows is a change too.
    for made in [
        "CREATE VIEW mine AS SELECT 1 AS one",
        "CREATE TABLE notes (note VARCHAR)",
    ] {
        laptop.tl(&["query", "--allow-writes", made]);
        let out = laptop.try_tl(&["hub", "pull", "--json"]);
        assert!(String::from_utf8_lossy(&out.stdout).contains("unsynced_changes"));
        laptop.tl(&["hub", "push"]);
    }
}

/// Treeline rewrites the file itself, and a pull can be stopped halfway.
#[test]
fn pulling_goes_on_if_nothing_is_lost() {
    let (_hub, laptop, desktop) = hub_with_two_devices();
    let link = desktop.path().join("hub.json");
    let linked = || std::fs::read(&link).unwrap();
    let file = || std::fs::read(desktop.path().join("treeline.duckdb")).unwrap();
    for (n, tagged) in ["first", "second"].into_iter().enumerate() {
        tag(&laptop, "Whole Foods Market", tagged);
        laptop.tl(&["hub", "push"]);

        let as_it_came = file();
        desktop.tl(&[
            "query",
            "--allow-writes",
            "CREATE TABLE gone AS SELECT 1 AS one",
        ]);
        desktop.tl(&["query", "--allow-writes", "DROP TABLE gone"]);
        desktop.tl(&["compact"]);
        assert!(
            file() != as_it_came,
            "it's the same file, so this tests nothing"
        );

        let before = linked();
        desktop.tl(&["hub", "pull"]);
        assert!(tags(&desktop, "Whole Foods Market").contains(tagged));
        if n == 0 {
            std::fs::write(&link, before).unwrap();
            desktop.tl(&["hub", "pull"]);
        }
    }

    // Nothing to lose either: a database without anything in it that has never synced
    let (hub, _, _) = hub_with_two_devices();
    let empty = Treeline::new();
    empty.tl(&["status"]);
    hub.link(&empty, "empty");
    empty.tl(&["hub", "pull"]);
    assert_eq!(transactions(&empty), 3);

    let own_data = linked_with_own_data(&hub);
    assert!(!own_data.try_tl(&["hub", "pull"]).status.success());
    assert_eq!(transactions(&own_data), 1);
}

/// The files of a plugin, as installing it puts them there
fn install(device: &Treeline, version: &str) {
    let dir = device.path().join("plugins/demo");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = json!({"id": "demo", "name": "Demo", "version": version});
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    std::fs::write(dir.join("index.js"), version).unwrap();
}

/// A device syncs all its plugins, also those it hasn't updated yet.
#[test]
fn an_old_plugin_doesnt_replace_a_newer_one() {
    let (hub, laptop, desktop) = hub_with_two_devices();
    let versions = || {
        [&laptop, &desktop, &hub._data].map(|place| {
            let file = place.path().join("plugins/demo/index.js");
            std::fs::read_to_string(file).unwrap_or_default()
        })
    };
    install(&laptop, "0.9.0");
    tag(&laptop, "Whole Foods Market", "first");
    laptop.tl(&["hub", "push"]);
    desktop.tl(&["hub", "pull"]);
    assert_eq!(versions(), ["0.9.0", "0.9.0", "0.9.0"]);

    // Updated on the desktop. Then something changes on the hub, which still has the old one.
    install(&desktop, "0.10.0");
    tag(&laptop, "Whole Foods Market", "second");
    laptop.tl(&["hub", "push"]);
    let watching = watch(&desktop);
    wait_until("the change arrives", || {
        tags(&desktop, "Whole Foods Market").contains("second")
    });
    drop(watching);
    assert_eq!(versions(), ["0.9.0", "0.10.0", "0.9.0"]);

    // The hub gets the new one, and after that changes from the laptop.
    tag(&desktop, "Netflix Subscription", "streaming");
    desktop.tl(&["hub", "push"]);
    tag(&laptop, "Payroll Deposit", "pay");
    laptop.tl(&["hub", "push"]);
    assert_eq!(versions(), ["0.9.0", "0.10.0", "0.10.0"]);
    desktop.tl(&["hub", "pull"]);

    // And the laptop gets it with the next change.
    tag(&desktop, "Netflix Subscription", "shows");
    desktop.tl(&["hub", "push"]);
    laptop.tl(&["hub", "pull"]);
    assert_eq!(versions(), ["0.10.0", "0.10.0", "0.10.0"]);
}

/// A plugin with a table, a query and two commands, and no page that matters
fn install_jots(device: &Treeline) {
    let long = "add-with-a-name-that-is-longer-than-what-the-log-shows";
    let dir = device.path().join("plugins/jots");
    let add = "INSERT INTO plugin_jots.jots VALUES ($text)";
    let files = [
        ("index.js", "page"),
        (
            "migrations/001_create_jots.sql",
            "CREATE TABLE plugin_jots.jots (text VARCHAR PRIMARY KEY)",
        ),
        (
            "queries/all.sql",
            "SELECT text FROM plugin_jots.jots ORDER BY text",
        ),
        ("commands/add.sql", add),
        (&format!("commands/{long}.sql"), add),
    ];
    for (name, content) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    let command =
        json!({ "description": "Add", "then": "all", "params": { "text": { "type": "text" } } });
    let manifest = json!({ "id": "jots", "name": "Jots", "version": "1.0.0", "complete": true,
        "queries": { "all": { "description": "All" } }, "commands": { "add": command, long: command } });
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
}

#[test]
fn an_ai_uses_a_plugin_through_the_hub() {
    let (hub, laptop, desktop) = hub_with_two_devices();
    install_jots(&laptop);
    tag(&laptop, "Whole Foods Market", "food");
    laptop.tl(&["hub", "push"]);
    let jots = |device: &Treeline| {
        let said: Value = json(&device.tl(&["jots", "all", "--json"]));
        said["rows"].clone()
    };

    // Nobody has opened the plugin yet, so its table isn't there. Asking again changes nothing.
    let ask = hub.connect_ai();
    assert_eq!(ask("jots_all", json!({})), json!({ "rows": [] }));
    let hash = || {
        let meta = std::fs::read_to_string(hub._data.path().join("hub-sync.json"));
        json(&meta.unwrap())["current_hash"].clone()
    };
    let before = hash();
    ask("jots_all", json!({}));
    assert_eq!(hash(), before);

    // What an AI adds there gets to the devices, also to one that has created the table itself.
    let added = ask("jots_add", json!({ "text": "from the AI" }));
    assert_eq!(added, json!({ "rows": [{ "text": "from the AI" }] }));
    desktop.tl(&["hub", "pull"]);
    assert_eq!(jots(&desktop), json!([["from the AI"]]));
    laptop.tl(&["jots", "add", "--text", "from the laptop"]);
    laptop.tl(&["hub", "push"]);
    desktop.tl(&["hub", "pull"]);
    for device in [&laptop, &desktop] {
        assert_eq!(jots(device), json!([["from the AI"], ["from the laptop"]]));
    }

    // Somebody who may only read can't use the commands.
    let reader = hub.connect_ai_that_may("read");
    let long = "jots_add_with_a_name_that_is_longer_than_what_the_log_shows";
    assert_eq!(
        answer(&reader("jots_all", json!({})))["rows"][1]["text"],
        "from the laptop"
    );
    for tool in ["jots_add", long] {
        let refused = reader(tool, json!({ "text": "not allowed" }));
        assert!(
            refused["result"].is_null() && refused.to_string().contains("insufficient_scope"),
            "{refused}"
        );
    }
    assert_eq!(
        ask("jots_all", json!({}))["rows"].as_array().unwrap().len(),
        2
    );
    assert!(
        ask(long, json!({ "text": "allowed" }))["rows"]
            .as_array()
            .unwrap()
            .len()
            == 3
    );
}

/// An earlier version of Treeline only downloads a plugin's page, and syncs that.
#[test]
fn a_complete_plugin_stays_complete() {
    let (hub, laptop, desktop) = hub_with_two_devices();
    let plugin = |place: &Treeline, complete: bool| {
        let dir = place.path().join("plugins/demo");
        std::fs::create_dir_all(dir.join("queries")).unwrap();
        let manifest = json!({ "id": "demo", "name": "Demo", "version": "1.0.0", "complete": complete,
            "queries": { "all": { "description": "All" } } });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        std::fs::write(dir.join("index.js"), "page").unwrap();
        std::fs::write(dir.join("queries/all.sql"), "SELECT 1").unwrap();
        if !complete {
            std::fs::remove_dir_all(dir.join("queries")).unwrap();
        }
    };
    let has = |place: &Treeline| place.path().join("plugins/demo/queries/all.sql").exists();

    plugin(&desktop, true);
    tag(&desktop, "Whole Foods Market", "first");
    desktop.tl(&["hub", "push"]);
    plugin(&laptop, false);
    laptop.tl(&["hub", "push"]);
    tag(&laptop, "Netflix Subscription", "second");
    laptop.tl(&["hub", "push"]);
    desktop.tl(&["hub", "pull"]);
    assert!(tags(&desktop, "Netflix Subscription").contains("second"));
    assert!(has(&desktop) && has(&hub._data));

    // And whoever doesn't have all of it gets it.
    tag(&desktop, "Payroll Deposit", "pay");
    desktop.tl(&["hub", "push"]);
    laptop.tl(&["hub", "pull"]);
    assert!(has(&laptop));
}

#[test]
fn pulling_asks_for_the_password_only_to_look_for_changes() {
    let (_hub, laptop, _desktop) = hub_with_two_devices();
    let database = laptop.path().join("treeline.duckdb");
    let backups = BackupService::new(laptop.path().into(), "treeline.duckdb".into());
    let encryption = EncryptionService::new(laptop.path().into(), database);
    encryption.encrypt("the password", &backups).unwrap();
    let with_password = |args: &[&str]| {
        let out = laptop
            .command(args)
            .env("TL_DB_PASSWORD", "the password")
            .output();
        let out = out.unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), said)
    };
    assert!(with_password(&["hub", "push"]).0);
    laptop.tl(&["hub", "pull"]);

    let rename = "UPDATE sys_accounts SET name = 'Joint'";
    assert!(with_password(&["query", "--allow-writes", rename]).0);
    let nobody_there = laptop
        .command(&["hub", "pull"])
        .stdin(Stdio::null())
        .output();
    assert!(!nobody_there.unwrap().status.success());
    let (pulled, said) = with_password(&["hub", "pull"]);
    assert!(!pulled && said.contains("aren't on the hub yet"), "{said}");

    assert!(with_password(&["hub", "push"]).0);
    assert!(with_password(&["compact"]).0);
    let (pulled, said) = with_password(&["hub", "pull"]);
    assert!(pulled, "{said}");
}

#[test]
fn a_new_computer_with_data_picks_a_side() {
    let (hub, laptop, _desktop) = hub_with_two_devices();

    let takes_hub = linked_with_own_data(&hub);
    let report: serde_json::Value =
        serde_json::from_str(&takes_hub.tl(&["hub", "conflicts", "--json"])).unwrap();
    assert_eq!(report["whole_choice"]["local"]["transactions"], 1);
    assert_eq!(report["whole_choice"]["hub"]["transactions"], 3);
    takes_hub.tl(&["hub", "resolve", "hub"]);
    assert_eq!(transactions(&takes_hub), 3);

    let replaces_hub = linked_with_own_data(&hub);
    replaces_hub.tl(&["hub", "resolve", "local"]);
    assert_eq!(transactions(&replaces_hub), 1);
    laptop.tl(&["hub", "pull"]);
    assert_eq!(transactions(&laptop), 1);
}

#[test]
fn linking_again_with_the_same_data_needs_no_decision() {
    let (hub, laptop, _desktop) = hub_with_two_devices();
    laptop.tl(&["hub", "unlink"]);
    hub.link(&laptop, "laptop again");
    assert!(laptop.tl(&["hub", "push", "--json"]).contains("no_changes"));

    tag(&laptop, "Netflix Subscription", "streaming");
    laptop.tl(&["hub", "push"]);
    assert_eq!(transactions(&laptop), 3);
}

/// `tl hub watch` does what the app does in the background.
fn watch(device: &Treeline) -> Running {
    Running(
        device
            .command(&["hub", "watch", "--poll", "1", "--debounce", "1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < deadline, "waited too long until {what}");
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[test]
fn a_computer_that_only_reads_keeps_getting_changes() {
    let (_hub, laptop, desktop) = hub_with_two_devices();
    // The hub turns this away like a sign-in that expired, as after a month.
    let config = desktop.path().join("hub.json");
    let read = || -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap_or_default()
    };
    let mut hub = read();
    let last_synced = hub["baseHash"].clone();
    assert!(hub["accessToken"].is_string() && last_synced.is_string());
    hub["accessToken"] = "expired".into();
    std::fs::write(&config, hub.to_string()).unwrap();

    let _watch = watch(&desktop);
    tag(&laptop, "Netflix Subscription", "streaming");
    laptop.tl(&["hub", "push"]);
    // Looking in the database would count as a change here, and push it.
    wait_until("the change arrives", || {
        let synced = &read()["baseHash"];
        synced.is_string() && *synced != last_synced
    });
    assert_eq!(tags(&desktop, "Netflix Subscription"), "streaming");
}

#[test]
fn an_empty_computer_starts_from_the_hubs_data() {
    let (hub, laptop, _desktop) = hub_with_two_devices();
    let new = Treeline::new();
    new.tl(&["status"]);
    hub.link(&new, "new");
    let _watch = watch(&new);
    wait_until("the hub's data arrives", || transactions(&new) == 3);
    laptop.tl(&["hub", "pull"]);
    assert_eq!(transactions(&laptop), 3);
}

#[test]
fn both_sides_are_backed_up_before_a_merge() {
    let (hub, laptop, desktop) = hub_with_two_devices();
    tag(&laptop, "Whole Foods Market", "groceries");
    laptop.tl(&["hub", "push"]);
    tag(&desktop, "Netflix Subscription", "streaming");
    let backups = |device: &Treeline| {
        let list: serde_json::Value =
            serde_json::from_str(&device.tl(&["backup", "list", "--json"])).unwrap();
        list.as_array().map_or(0, Vec::len)
    };
    let before = (backups(&desktop), backups(&hub._data));
    desktop.tl(&["hub", "push"]);
    assert_eq!(tags(&desktop, "Whole Foods Market"), "groceries");
    assert_eq!(backups(&desktop), before.0 + 1);
    assert_eq!(backups(&hub._data), before.1 + 1);

    // It's what was there before
    let newest: serde_json::Value =
        serde_json::from_str(&desktop.tl(&["backup", "list", "--json"])).unwrap();
    desktop.tl(&[
        "backup",
        "restore",
        newest[0]["name"].as_str().unwrap(),
        "--force",
    ]);
    assert_eq!(tags(&desktop, "Whole Foods Market"), "");
    assert_eq!(tags(&desktop, "Netflix Subscription"), "streaming");
}

/// The desktop app does this when it opens, before it asks the bank for anything.
#[test]
fn watching_starts_with_the_changes_from_both() {
    let (_hub, laptop, desktop) = hub_with_two_devices();
    tag(&laptop, "Whole Foods Market", "groceries");
    laptop.tl(&["hub", "push"]);
    // Changed too, while nothing was watching
    tag(&desktop, "Netflix Subscription", "streaming");

    // It looks for changes on the hub only after an hour, except at the start.
    let watch = desktop.command(&["hub", "watch", "--poll", "3600"]).spawn();
    let _watch = Running(watch.unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    while tags(&desktop, "Whole Foods Market") != "groceries" {
        assert!(Instant::now() < deadline, "nothing came from the hub");
        std::thread::sleep(Duration::from_millis(500));
    }
    assert_eq!(tags(&desktop, "Netflix Subscription"), "streaming");
}

/// Make a backup, and get its name.
fn back_up(device: &Treeline) -> String {
    device.tl(&["backup", "create"]);
    let backups = std::fs::read_dir(device.path().join("backups")).unwrap();
    let names = backups.map(|b| b.unwrap().file_name().into_string().unwrap());
    names.max().unwrap()
}

#[test]
fn restoring_a_backup_when_nobody_else_changed_anything() {
    let (_hub, laptop, desktop) = hub_with_two_devices();
    let backup = back_up(&laptop);
    sync_with_bank(&laptop, "TRN-1", "2026-05-04");
    tag(&laptop, "Whole Foods Market", "groceries");
    laptop.tl(&["hub", "push"]);
    laptop.tl(&["backup", "restore", &backup, "--force"]);
    laptop.tl(&["hub", "push"]);
    desktop.tl(&["hub", "pull"]);
    for device in [&laptop, &desktop] {
        assert_eq!(transactions(device), 4);
        assert_eq!(tags(device, "Whole Foods Market"), "");
    }
}

/// That can happen after changing the password a few times.
#[test]
fn restoring_a_backup_with_nothing_to_compare_it_to_is_a_question() {
    let (_hub, laptop, desktop) = hub_with_two_devices();
    let backup = back_up(&laptop);
    sync_with_bank(&laptop, "TRN-1", "2026-05-04");
    laptop.tl(&["hub", "push"]);
    laptop.tl(&["backup", "restore", &backup, "--force"]);
    std::fs::remove_file(laptop.path().join(".treeline.base.duckdb")).unwrap();

    let out = laptop.try_tl(&["hub", "push", "--json"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("no_base_snapshot"));
    desktop.tl(&["hub", "pull"]);
    assert_eq!(transactions(&desktop), 4);
    laptop.tl(&["hub", "resolve", "hub"]);
    assert_eq!(transactions(&laptop), 4);
}

#[test]
fn restoring_a_backup_doesnt_lose_what_the_bank_sent_since() {
    let (_hub, laptop, desktop) = hub_with_two_devices();
    let backup = back_up(&laptop);
    sync_with_bank(&laptop, "TRN-1", "2026-05-04");
    tag(&laptop, "Whole Foods Market", "groceries");
    laptop.tl(&["hub", "push"]);
    desktop.tl(&["hub", "pull"]);
    tag(&desktop, "Netflix Subscription", "tv");
    desktop.tl(&["hub", "push"]);

    laptop.tl(&["backup", "restore", &backup, "--force"]);
    assert_eq!(transactions(&laptop), 3);
    laptop.tl(&["hub", "push"]);
    desktop.tl(&["hub", "pull"]);
    for device in [&laptop, &desktop] {
        assert_eq!(transactions(device), 4);
        assert_eq!(tags(device, "Whole Foods Market"), "");
        assert_eq!(tags(device, "Netflix Subscription"), "tv");
    }

    // That was for one sync only. What's deleted from now on is deleted.
    laptop.tl(&[
        "query",
        "--allow-writes",
        "DELETE FROM sys_transactions WHERE sf_id = 'TRN-1'",
    ]);
    tag(&desktop, "Payroll Deposit", "work");
    desktop.tl(&["hub", "push"]);
    laptop.tl(&["hub", "push"]);
    assert_eq!(transactions(&laptop), 3);
}

/// Tags a transaction in the moment between "nothing changed here" and replacing the
/// data with the hub's.
struct TagsWhilePulling<'a> {
    device: &'a Treeline,
    ready: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl WatchObserver for TagsWhilePulling<'_> {
    fn on_event(&mut self, event: WatchEvent) {
        match event {
            WatchEvent::Pulling => tag(self.device, "Whole Foods Market", "groceries"),
            WatchEvent::Ready => self.ready.store(true, Ordering::Relaxed),
            WatchEvent::Pulled { .. } | WatchEvent::AutoMerged { .. } => {
                self.stop.store(true, Ordering::Relaxed)
            }
            _ => {}
        }
    }
}

#[test]
fn a_change_made_while_the_hubs_data_arrives_isnt_lost() {
    for hub_changes_first in [true, false] {
        let (_hub, laptop, desktop) = hub_with_two_devices();
        let change_the_hub = || {
            tag(&laptop, "Netflix Subscription", "streaming");
            laptop.tl(&["hub", "push"]);
        };
        if hub_changes_first {
            change_the_hub();
        }

        let (ready, stop) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut observer = TagsWhilePulling {
                    device: &desktop,
                    ready: ready.clone(),
                    stop: stop.clone(),
                };
                let ctx = TreelineContext::new(desktop.path(), None).unwrap();
                let options = WatchOptions {
                    poll: Duration::from_secs(1),
                    ..Default::default()
                };
                HubClient::new(desktop.path().to_path_buf())
                    .watch(&ctx, options, &mut observer, stop.clone())
                    .unwrap();
            });
            if !hub_changes_first {
                wait_until("the watcher is ready", || ready.load(Ordering::Relaxed));
                change_the_hub();
            }
            wait_until("the hub's data arrives", || stop.load(Ordering::Relaxed));
        });

        assert_eq!(tags(&desktop, "Netflix Subscription"), "streaming");
        assert_eq!(tags(&desktop, "Whole Foods Market"), "groceries");
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cut {
    /// The hub never gets what was sent.
    Request,
    /// The hub gets it, but its answer is lost.
    Answer,
}

/// The connection of a device to the hub, which can be cut while it sends its data.
struct Cable {
    /// After how many pushes that still get through
    cut: Arc<Mutex<Option<(usize, Cut)>>>,
}

impl Cable {
    /// Put it between a device and the hub it's linked to.
    fn between(device: &Treeline, hub: &Hub) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = device.path().join("hub.json");
        let mut link: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        link["url"] = format!("http://{}", listener.local_addr().unwrap()).into();
        std::fs::write(&config, link.to_string()).unwrap();

        let cable = Self {
            cut: Arc::default(),
        };
        let (cut, http, url) = (cable.cut.clone(), hub.http.clone(), hub.url.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let _ = pass_on(stream.unwrap(), &cut, &http, &url);
            }
        });
        cable
    }

    fn cut_after(&self, pushes: usize, cut: Cut) {
        *self.cut.lock().unwrap() = Some((pushes, cut));
    }
}

/// One request to the hub, and its answer
fn pass_on(
    stream: TcpStream,
    cut: &Mutex<Option<(usize, Cut)>>,
    http: &reqwest::blocking::Client,
    hub: &str,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut words = first.split_whitespace();
    let (Some(method), Some(path)) = (words.next(), words.next()) else {
        return Ok(());
    };
    let mut request = http.request(method.parse().unwrap(), format!("{hub}{path}"));
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let Some((name, value)) = line.trim().split_once(": ") else {
            break;
        };
        match name.to_lowercase().as_str() {
            "content-length" => length = value.parse().unwrap(),
            "host" | "connection" => {}
            _ => request = request.header(name, value),
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;

    let mut now = None;
    if path.starts_with("/api/push") {
        let mut cut = cut.lock().unwrap();
        now = match cut.take() {
            Some((0, how)) => Some(how),
            Some((pushes, how)) => {
                *cut = Some((pushes - 1, how));
                None
            }
            None => None,
        };
    }
    if now == Some(Cut::Request) {
        return Ok(());
    }
    let answer = request.body(body).send().unwrap();
    if now == Some(Cut::Answer) {
        return Ok(());
    }
    let status = answer.status();
    let body = answer.bytes().unwrap();
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)
}

/// A bank account that wasn't there before. Every device gives it an id of its own,
/// unless it already has the account.
fn new_bank_account(device: &Treeline, sf_id: &str) {
    device.tl(&[
        "query",
        "--allow-writes",
        &format!(
            "INSERT INTO sys_accounts (account_id, name, currency, sf_id, sf_name, created_at, updated_at)
             SELECT uuid()::VARCHAR, 'Bank {sf_id}', 'USD', '{sf_id}', 'Bank {sf_id}', now()::TIMESTAMP, now()::TIMESTAMP"
        ),
    ]);
}

/// The bank sends a transaction for each of the new accounts that this device has.
fn new_accounts_transactions(device: &Treeline) {
    device.tl(&[
        "query",
        "--allow-writes",
        "INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date, tags, sf_id, sf_description, sf_amount, created_at, updated_at)
         SELECT uuid()::VARCHAR, account_id, -7.5, 'Kiosk', '2026-05-04', '2026-05-04', [], 'TRN-' || sf_id, 'Kiosk', '-7.5', now()::TIMESTAMP, now()::TIMESTAMP
         FROM sys_accounts WHERE sf_name LIKE 'Bank ACT-%'",
    ]);
}

/// What came with a merge that was cut off is on both sides then.
#[test]
fn a_sync_goes_on_after_its_connection_was_cut() {
    for cut in [Cut::Request, Cut::Answer] {
        let (hub, laptop, desktop) = hub_with_two_devices();
        let cable = Cable::between(&desktop, &hub);

        new_bank_account(&laptop, "ACT-1");
        tag(&laptop, "Netflix Subscription", "streaming");
        laptop.tl(&["hub", "push"]);
        new_bank_account(&desktop, "ACT-2");
        tag(&desktop, "Whole Foods Market", "groceries");
        // The first push finds out that the hub has something new. The second one sends
        // the merged data.
        cable.cut_after(1, cut);
        let out = desktop.try_tl(&["hub", "push"]);
        assert!(!out.status.success(), "{cut:?}: {out:?}");
        assert_eq!(
            tags(&desktop, "Netflix Subscription"),
            "streaming",
            "{cut:?}"
        );

        // Life goes on: both get the same from the bank, and somebody changes a tag that
        // came with the merge.
        laptop.tl(&["hub", "pull"]);
        let accounts = laptop.number("SELECT count(*) FROM sys_accounts WHERE sf_id IS NOT NULL");
        assert_eq!(accounts, if cut == Cut::Answer { 2 } else { 1 });
        for device in [&laptop, &desktop] {
            new_accounts_transactions(device);
        }
        tag(&laptop, "Netflix Subscription", "shows");
        laptop.tl(&["hub", "push"]);

        let said = desktop.tl(&["hub", "push", "--json"]);
        assert!(!said.contains("conflict"), "{cut:?}: {said}");
        laptop.tl(&["hub", "pull"]);
        for device in [&laptop, &desktop] {
            assert_eq!(transactions(device), 5, "{cut:?}");
            assert_eq!(device.number("SELECT count(*) FROM sys_accounts"), 3);
            assert_eq!(
                tags(device, "Netflix Subscription"),
                "streaming,shows",
                "{cut:?}"
            );
            assert_eq!(tags(device, "Whole Foods Market"), "groceries", "{cut:?}");
        }
    }
}
