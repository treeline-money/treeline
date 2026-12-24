//! Two devices sharing data through a hub, with every part a real `tl` process:
//! `tl serve`, linking with the device code, then pushing and pulling.

mod common;

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use common::Treeline;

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
        let data = Treeline::new();
        // Let the OS pick a free port, then hand it to the hub.
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
            .to_string();
        let process = data
            .command(&["serve", "--port", &port])
            .env("TL_HUB_TOKEN", MASTER_TOKEN)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let hub = Self {
            url: format!("http://127.0.0.1:{port}"),
            http: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(10))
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
    let hub = Hub::start();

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
