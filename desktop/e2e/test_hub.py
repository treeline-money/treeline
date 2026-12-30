"""Using Treeline with a hub, from linking to unlinking. The hub and the other
computer are both real `tl` processes with folders of their own."""

import json
import os
import shutil
import subprocess
import tempfile
import threading
import time
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path

import pytest
from selenium.webdriver.common.by import By
from selenium.webdriver.common.keys import Keys

from conftest import TL_BINARY, run_tl
from helpers import (
    click,
    click_button,
    close_settings,
    fill,
    navigate_to,
    open_settings,
    page_restarts,
    press,
    screenshot,
    wait_for,
    wait_gone,
    wait_text,
    wait_until,
)

SEED = {}

MASTER_TOKEN = "test-master-token-for-the-hub-ui-tests"
PASSWORD = "correct horse battery"
CSV = """Date,Amount,Description
2026-04-01,-85.50,Whole Foods Market
2026-04-02,-12.99,Netflix Subscription
2026-04-03,2500.00,Payroll Deposit
"""


class Hub:
    def __init__(self, folder: Path, copy_of: "Laptop | None" = None, password: str = ""):
        if copy_of:
            shutil.copytree(copy_of.dir, folder)
        else:
            folder.mkdir()
        env = {
            **os.environ,
            "TREELINE_DIR": str(folder),
            "TREELINE_DISABLE_UPDATE_CHECKS": "1",
            "TL_KEYCHAIN_SERVICE": "treeline-e2e-hub",
            "TL_HUB_TOKEN": MASTER_TOKEN,
        }
        if password:
            env["TL_DB_PASSWORD"] = password
        self.process = subprocess.Popen(
            [TL_BINARY, "serve", "--port", "0"],
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            encoding="utf-8",
        )
        said = []
        for line in self.process.stderr:
            said.append(line)
            if "starting on " in line:
                break
        else:
            raise AssertionError(f"the hub didn't start: {''.join(said)}")
        self.url = line.split("starting on ")[1].strip()
        # Keep reading so the hub never blocks on a full pipe.
        threading.Thread(target=self.process.stderr.read, daemon=True).start()
        wait_until("the hub starts", self.is_up, timeout=60)

    def is_up(self) -> bool:
        try:
            return urllib.request.urlopen(f"{self.url}/health", timeout=2).status == 200
        except OSError:
            return False

    def approve(self, sign_in_url: str):
        """What the owner does in the browser that opens."""
        code = urllib.parse.parse_qs(urllib.parse.urlparse(sign_in_url).query)["user_code"][0]
        form = {"user_code": code, "hub_token": MASTER_TOKEN, "client_name": "test"}
        data = urllib.parse.urlencode(form).encode()
        assert urllib.request.urlopen(f"{self.url}/authorize", data, timeout=10).status == 200

    def stop(self):
        self.process.kill()
        self.process.wait()


class Laptop:
    """Another computer, using the command line."""

    def __init__(self, folder: Path):
        folder.mkdir()
        self.dir = str(folder)

    def tl(self, *args, env=None):
        return run_tl(self.dir, *args, env=env)

    def link(self, hub: Hub):
        env = {**os.environ, "TREELINE_DIR": self.dir, "TREELINE_DISABLE_UPDATE_CHECKS": "1"}
        link = subprocess.Popen(
            [TL_BINARY, "hub", "link", "--url", hub.url, "--name", "laptop"],
            env=env,
            stderr=subprocess.PIPE,
            encoding="utf-8",
        )
        for line in link.stderr:
            if "user_code=" in line:
                hub.approve(line.strip())
                break
        link.communicate(timeout=60)
        assert link.returncode == 0

    def tag(self, description: str, tag: str):
        rows = json.loads(
            self.tl(
                "query",
                "SELECT transaction_id::VARCHAR FROM sys_transactions "
                f"WHERE description = '{description}'",
                "--json",
            )
        )["rows"]
        self.tl("tag", tag, "--ids", rows[0][0])

    def tags(self, description: str) -> str:
        return tags_in(self.dir, description)


def tags_in(folder, description: str) -> str:
    sql = (
        "SELECT coalesce(array_to_string(tags, ','), '') FROM sys_transactions "
        f"WHERE description = '{description}'"
    )
    rows = json.loads(run_tl(str(folder), "query", sql, "--json"))["rows"]
    return rows[0][0] if rows else ""


@pytest.fixture(scope="module")
def world():
    """A hub that already has a laptop's transactions."""
    root = Path(tempfile.mkdtemp(prefix="treeline-hub-"))
    hub = Hub(root / "hub")
    laptop = Laptop(root / "laptop")
    csv = root / "checking.csv"
    csv.write_text(CSV)
    laptop.tl("import", str(csv), "--account", "Checking", "--create-if-not-exists")
    laptop.link(hub)
    laptop.tl("hub", "push")
    yield hub, laptop
    hub.stop()
    shutil.rmtree(root, ignore_errors=True)


def link_in_app(driver, hub: Hub):
    """Settings → Hub → Link a hub, up to where the app has heard back."""
    open_settings(driver, "Hub")
    click_button(driver, "Link a hub", within=".settings-main")
    fill(driver, "#hub-link-url", hub.url)
    click_button(driver, "Continue", within=".sub-modal-actions")
    sign_in = wait_text(driver, ".link-value", "user_code=").text
    screenshot(driver, "hub-01-waiting")
    hub.approve(sign_in)


def transactions(app) -> int:
    return app.query("SELECT count(*) FROM sys_transactions")[0][0]


def test_linking_an_empty_computer_gets_the_hubs_data(app, world):
    hub, laptop = world
    assert transactions(app) == 0
    with page_restarts(app.driver):
        link_in_app(app.driver, hub)
        wait_until("the data arrives", lambda: transactions(app) == 3)

    wait_for(app.driver, ".sidebar-footer", timeout=60)
    open_settings(app.driver, "Hub")
    wait_text(app.driver, ".hub-name", "Connected to hub")
    screenshot(app.driver, "hub-02-linked", delay_seconds=1)
    close_settings(app.driver)

    laptop.tl("hub", "pull")
    assert laptop.tags("Whole Foods Market") == ""


def tag_in_app(driver, description: str, tag: str):
    navigate_to(driver, "transactions")
    row = wait_text(driver, '[role="option"]', description)
    row.find_element(By.CSS_SELECTOR, ".add-tag-placeholder").click()
    fill(driver, ".inline-row-editor input", tag)
    press(driver, Keys.ENTER)
    wait_text(driver, ".row-tags .tag", tag)


def test_a_change_in_the_app_reaches_the_laptop(app, world):
    _, laptop = world
    tag_in_app(app.driver, "Netflix Subscription", "streaming")

    def arrived():
        laptop.tl("hub", "pull")
        return laptop.tags("Netflix Subscription") == "streaming"

    wait_until("the tag reaches the laptop", arrived)
    wait_text(app.driver, ".hub-watch", "Up to date")


def test_a_change_on_the_laptop_shows_up_in_the_app(app, world):
    _, laptop = world
    laptop.tag("Whole Foods Market", "groceries")
    laptop.tl("hub", "push")
    wait_text(app.driver, ".row-tags .tag", "groceries", timeout=120)


def test_settings_from_another_computer_stay(app, world):
    """The app used to put back the settings it had started with."""
    _, laptop = world
    favorite = {"favorite": "groceries"}
    path = Path(laptop.dir) / "settings.json"
    settings = json.loads(path.read_text()) if path.exists() else {}
    settings.setdefault("plugins", {})["budget"] = favorite
    path.write_text(json.dumps(settings))
    laptop.tag("Netflix Subscription", "shows")
    laptop.tl("hub", "push")

    def in_app():
        return json.loads((app.dir / "settings.json").read_text())

    wait_until("the settings arrive", lambda: in_app()["plugins"].get("budget") == favorite)
    wait_text(app.driver, ".row-tags .tag", "shows", timeout=60)
    # Any setting that's changed in the app now
    open_settings(app.driver, "General")
    before = in_app()["app"].get("autoSyncOnStartup", True)
    click(app.driver, ".settings-main label", "Auto-sync on startup")
    wait_until("it's saved", lambda: in_app()["app"].get("autoSyncOnStartup", True) != before)
    close_settings(app.driver)
    assert in_app()["plugins"]["budget"] == favorite


def test_conflicting_changes_are_settled_in_the_app(app, world):
    _, laptop = world
    laptop.tag("Payroll Deposit", "salary")
    laptop.tl("hub", "push")
    # Before the app looks for changes again, which is what makes it a conflict.
    tag_in_app(app.driver, "Payroll Deposit", "income")

    click(app.driver, ".hub-watch-clickable", "Conflict", timeout=120)
    wait_text(app.driver, ".conflict-list", "salary")
    screenshot(app.driver, "hub-03-conflict", delay_seconds=0.3)
    click_button(app.driver, "Keep this device's values", within=".sub-modal-actions")
    wait_gone(app.driver, ".sub-modal", timeout=60)

    laptop.tl("hub", "pull")
    assert laptop.tags("Payroll Deposit") == "income"
    assert tags_in(app.dir, "Payroll Deposit") == "income"
    # Syncing has to go on afterwards.
    wait_text(app.driver, ".hub-watch", "Up to date", timeout=60)


def add_day(tl, who: str, day: str):
    """One a day is all this table allows. So if both sides add one, it can't be merged."""
    tl("query", "--allow-writes", f"INSERT INTO days VALUES ('{who} {day}', '{day}')")


def days(app) -> list:
    return [row[0] for row in app.query("SELECT id FROM days ORDER BY day")]


def days_in(backup: Path) -> int:
    """How many days a backup has."""
    folder = Path(tempfile.mkdtemp(prefix="treeline-backup-"))
    with zipfile.ZipFile(backup) as archive:
        archive.extract("treeline.duckdb", folder)
    known = "SELECT count(*) FROM duckdb_tables() WHERE table_name = 'days'"
    query = lambda sql: json.loads(run_tl(str(folder), "query", sql, "--json"))["rows"][0][0]
    try:
        return query("SELECT count(*) FROM days") if query(known) else 0
    finally:
        shutil.rmtree(folder, ignore_errors=True)


def test_when_merging_doesnt_work_the_app_asks_which_to_keep(app, world):
    _, laptop = world
    table = "CREATE TABLE days (id VARCHAR PRIMARY KEY, day DATE UNIQUE)"
    laptop.tl("query", "--allow-writes", table)
    laptop.tl("hub", "push")
    known = "SELECT count(*) FROM duckdb_tables() WHERE table_name = 'days'"
    wait_until("the table arrives", lambda: app.query(known)[0][0] == 1)

    add_day(laptop.tl, "laptop", "2026-05-01")
    laptop.tl("hub", "push")
    add_day(app.tl, "app", "2026-05-01")
    wait_text(app.driver, ".toast", "Syncing needs your help", timeout=120)
    screenshot(app.driver, "hub-03-cant-merge-toast", delay_seconds=0.5)
    assert days(app) == ["app 2026-05-01"]

    click_button(app.driver, "Choose", within=".toast")
    wait_text(app.driver, ".sides", "1 change since the last sync", timeout=60)
    screenshot(app.driver, "hub-03-cant-merge", delay_seconds=0.3)
    with page_restarts(app.driver):
        click_button(app.driver, "Use the hub's data", within=".sub-modal-actions")
    wait_for(app.driver, ".sidebar-footer", timeout=60)
    assert days(app) == ["laptop 2026-05-01"]

    # Then syncing works again.
    laptop.tag("Netflix Subscription", "again")
    laptop.tl("hub", "push")
    wait_until("a change arrives", lambda: "again" in tags_in(app.dir, "Netflix Subscription"))


def test_going_back_to_a_backup_when_merging_doesnt_work(app, world):
    _, laptop = world
    app.tl("backup", "create")
    laptop.tl("hub", "pull")
    laptop.tag("Netflix Subscription", "later")
    add_day(laptop.tl, "laptop", "2026-05-03")
    laptop.tl("hub", "push")
    add_day(app.tl, "app", "2026-05-03")
    click(app.driver, ".hub-watch-clickable", "Conflict", timeout=120)

    wait_text(app.driver, ".sides", "changes since the last sync", timeout=60)
    buttons = app.driver.find_elements(By.CSS_SELECTOR, ".sub-modal-actions button")
    assert "Decide later" not in [b.text for b in buttons]
    screenshot(app.driver, "hub-03-cant-merge-backup", delay_seconds=0.3)
    click_button(app.driver, "Restore a backup", within=".sub-modal-actions")
    wait_for(app.driver, ".backups label.selected")
    click_button(app.driver, "Back", within=".sub-modal-actions")
    wait_text(app.driver, ".sides", "This device")
    click_button(app.driver, "Restore a backup", within=".sub-modal-actions")

    # Trying to sync has made newer ones, which have the app's new row.
    made = json.loads(app.tl("backup", "list", "--json"))
    before = [b["name"] for b in made if days_in(app.dir / "backups" / b["name"]) == 1][0]
    click(app.driver, f'.backups input[value="{before}"]')
    screenshot(app.driver, "hub-03-restore-backup", delay_seconds=0.3)
    with page_restarts(app.driver):
        click_button(app.driver, "Restore and sync", within=".sub-modal-actions")
    wait_for(app.driver, ".sidebar-footer", timeout=60)
    assert days(app) == ["laptop 2026-05-01"]
    laptop.tl("hub", "pull")
    assert "later" not in laptop.tags("Netflix Subscription")


def test_choosing_a_side_can_turn_out_not_to_work(app, world):
    """There's also something to decide, so it only tries to merge after that."""
    _, laptop = world
    laptop.tag("Payroll Deposit", "bonus")
    add_day(laptop.tl, "laptop", "2026-05-02")
    laptop.tl("hub", "push")
    add_day(app.tl, "app", "2026-05-02")
    payroll = "SELECT transaction_id::VARCHAR FROM sys_transactions WHERE amount = 2500"
    app.tl("tag", "raise", "--ids", app.query(payroll)[0][0])

    click(app.driver, ".hub-watch-clickable", "Conflict", timeout=120)
    wait_text(app.driver, ".conflict-list", "bonus", timeout=60)
    click_button(app.driver, "Keep hub's values", within=".sub-modal-actions")
    wait_text(app.driver, ".sides", "changes since the last sync", timeout=60)
    assert "raise" in tags_in(app.dir, "Payroll Deposit")

    click_button(app.driver, "Keep this device's data", within=".sub-modal-actions")
    wait_gone(app.driver, ".sub-modal", timeout=60)
    assert days(app) == ["laptop 2026-05-01", "app 2026-05-02"]
    laptop.tl("hub", "pull")
    assert "raise" in laptop.tags("Payroll Deposit")
    wait_gone(app.driver, ".hub-watch-clickable")
    laptop.tag("Whole Foods Market", "goes on")
    laptop.tl("hub", "push")
    wait_until("a change arrives", lambda: "goes on" in tags_in(app.dir, "Whole Foods Market"))


def test_restarting_the_sync_keeps_its_status(app, world):
    """Settling a conflict stops syncing and starts it again. What stopped can
    say so after the new start."""
    app.driver.execute_script(
        "const { invoke } = window.__TAURI_INTERNALS__;"
        "invoke('stop_hub_watch').then(() => invoke('start_hub_watch'))"
    )
    time.sleep(5)
    wait_for(app.driver, ".hub-watch")


def test_unlinking_asks_first(app, world):
    link = app.dir / "hub.json"
    open_settings(app.driver, "Hub")
    click_button(app.driver, "Unlink device", within=".settings-main")
    wait_text(app.driver, ".confirm-modal", "Unlink this device?")
    screenshot(app.driver, "hub-04-unlink", delay_seconds=0.3)
    click_button(app.driver, "Cancel", within=".confirm-modal")
    wait_gone(app.driver, ".confirm-modal")
    assert link.exists()

    click_button(app.driver, "Unlink device", within=".settings-main")
    click_button(app.driver, "Unlink", within=".confirm-modal")
    wait_text(app.driver, ".settings-main", "isn't linked to a hub yet")
    assert not link.exists()
    assert transactions(app) == 3
    close_settings(app.driver)


def test_with_data_on_both_sides_the_app_asks_which_to_keep(app, world):
    hub, laptop = world
    # The app now has a tag that the hub doesn't.
    app.tl("tag", "movies", "--ids", *app.query(
        "SELECT transaction_id::VARCHAR FROM sys_transactions "
        "WHERE description = 'Netflix Subscription'"
    )[0])
    link_in_app(app.driver, hub)
    wait_text(app.driver, ".sides", "1 account, 3 transactions", timeout=60)
    screenshot(app.driver, "hub-05-choose", delay_seconds=0.3)

    click_button(app.driver, "Keep this device's data", within=".sub-modal-actions")
    wait_gone(app.driver, ".sub-modal", timeout=60)
    laptop.tl("hub", "pull")
    assert "movies" in laptop.tags("Netflix Subscription")
    close_settings(app.driver)


def test_an_encrypted_hub_asks_for_its_password(app, world, tmp_path):
    source = Laptop(tmp_path / "source")
    csv = tmp_path / "savings.csv"
    csv.write_text("Date,Amount,Description\n2026-05-01,10.00,Interest\n")
    source.tl("import", str(csv), "--account", "Savings", "--create-if-not-exists")
    source.tl("encrypt", "--json", env={"TREELINE_PASSWORD": PASSWORD})
    hub = Hub(tmp_path / "hub", copy_of=source, password=PASSWORD)
    try:
        open_settings(app.driver, "Hub")
        click_button(app.driver, "Unlink device", within=".settings-main")
        click_button(app.driver, "Unlink", within=".confirm-modal")
        wait_text(app.driver, ".settings-main", "isn't linked to a hub yet")
        close_settings(app.driver)

        link_in_app(app.driver, hub)
        wait_text(app.driver, ".sides", "Encrypted with a password", timeout=60)
        screenshot(app.driver, "hub-06-encrypted", delay_seconds=0.3)
        buttons = app.driver.find_elements(By.CSS_SELECTOR, ".sub-modal-actions button")
        assert "Keep this device's data" not in [b.text for b in buttons]
        click_button(app.driver, "Use the hub's data", within=".sub-modal-actions")

        fill(app.driver, "#unlock-password", PASSWORD, timeout=60)
        screenshot(app.driver, "hub-07-unlock")
        click_button(app.driver, "Unlock", within=".modal-actions")
        wait_gone(app.driver, "#unlock-password", timeout=60)
        navigate_to(app.driver, "transactions")
        wait_text(app.driver, '[role="option"]', "Interest")
        wait_for(app.driver, ".hub-watch", timeout=60)
        screenshot(app.driver, "hub-08-unlocked", delay_seconds=0.5)
    finally:
        hub.stop()
