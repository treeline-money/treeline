"""What's synced from a bank connection, and what's stored about it."""

import json
import os

from selenium.webdriver.common.by import By

from helpers import click, click_button, open_settings, wait_until, wait_text

SEED = {"sql": ["bank_connection.sql"]}


def stored(app, step):
    rows = app.query("SELECT integration_settings::VARCHAR FROM sys_integrations")
    settings = json.loads(rows[0][0]) if rows else None
    if path := os.environ.get("SAVE_STATE"):  # to compare two versions
        with open(path, "a") as f:
            f.write(json.dumps([step, settings], indent=1, sort_keys=True) + "\n")
    return settings


def choose(driver, account, mode):
    row = wait_text(driver, ".account-item", account)
    button = next(b for b in row.find_elements(By.CSS_SELECTOR, ".toggle-option") if b.text == mode)
    button.click()
    wait_until(f"{account}: {mode}", lambda: "active" in button.get_attribute("class"))


def test_choosing_what_to_sync(app):
    driver = app.driver
    open_settings(driver, "Integrations")
    choose(driver, "Checking", "Skip")
    first = stored(app, "skip")
    assert first["accountSettings"]["bank-1"] == {"balancesOnly": False, "disabled": True}
    # Other settings stay, like the ones the app doesn't show.
    assert first["accountSettings"]["bank-2"] == {"balancesOnly": True, "holdings": True}
    assert first["accessUrl"] == "https://made-up.invalid/simplefin"
    choose(driver, "Checking", "Balances only")
    choose(driver, "Savings", "Balances + Txns")
    accounts = stored(app, "modes")["accountSettings"]
    assert accounts["bank-1"] == {"balancesOnly": True, "disabled": False}
    assert accounts["bank-2"] == {"balancesOnly": False, "disabled": False, "holdings": True}


def test_pausing(app):
    driver = app.driver
    click_button(driver, "Pause Syncing")
    wait_text(driver, "button", "Resume Syncing")
    assert stored(app, "pause")["paused"] is True
    click_button(driver, "Resume Syncing")
    wait_text(driver, "button", "Pause Syncing")
    assert stored(app, "resume")["paused"] is False


def test_disconnecting(app):
    driver = app.driver
    click_button(driver, "Disconnect")
    click(driver, ".btn.danger", "Disconnect")
    wait_until("disconnected", lambda: stored(app, "disconnect") is None)
    assert app.query("SELECT count(*) FROM sys_accounts") == [[2]]
