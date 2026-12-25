"""Encrypting from Settings, locking, and unlocking with the password."""

import zipfile

import pytest
from selenium.webdriver.common.by import By

from helpers import click_button, fill, navigate_to, open_settings, screenshot, wait_for, wait_gone, wait_text

SEED = {
    "accounts": [
        {"file": "checking.csv", "name": "Test Checking", "type": "depository"},
    ],
}

PASSWORD = "correct horse 1"


def is_encrypted(backup) -> bool:
    """The start of a database file says whether the rest is encrypted."""
    with zipfile.ZipFile(backup) as z, z.open("treeline.duckdb") as db:
        header = db.read(21)
    assert header[8:12] == b"DUCK"
    return header[20] & 1 == 1


def test_enable_encryption(app):
    open_settings(app.driver, "Storage")
    click_button(app.driver, "Create Backup")
    wait_for(app.driver, ".backup-item")
    assert not any(is_encrypted(b) for b in (app.dir / "backups").glob("*.zip"))
    click_button(app.driver, "Enable Encryption", within=".encryption-actions")
    fill(app.driver, "#encrypt-password", PASSWORD)
    fill(app.driver, "#encrypt-password-confirm", PASSWORD)
    click_button(app.driver, "Enable Encryption", within=".sub-modal-actions")

    wait_for(app.driver, ".status-value.encrypted", timeout=60)
    screenshot(app.driver, "encryption-01-enabled", delay_seconds=0.3)
    # Nothing on this computer can be read without the password.
    backups = list((app.dir / "backups").glob("*.zip"))
    assert backups and all(is_encrypted(b) for b in backups), backups
    # The file itself can't be read without the password.
    with pytest.raises(RuntimeError):
        app.query("SELECT count(*) FROM sys_transactions")


def test_locked_database_needs_the_password(app):
    click_button(app.driver, "Lock", within=".encryption-actions")
    wait_text(app.driver, ".encryption-actions", "Locked")

    app.restart()
    fill(app.driver, "#unlock-password", "not the password", timeout=60)
    click_button(app.driver, "Unlock", within=".modal-actions")
    wait_text(app.driver, ".error-message", "Invalid password")
    assert not app.driver.find_elements(By.CSS_SELECTOR, "aside.sidebar")

    fill(app.driver, "#unlock-password", PASSWORD)
    click_button(app.driver, "Unlock", within=".modal-actions")
    wait_gone(app.driver, "#unlock-password", timeout=60)

    navigate_to(app.driver, "transactions")
    wait_text(app.driver, '[role="option"]', "Whole Foods Market")
    screenshot(app.driver, "encryption-02-unlocked", delay_seconds=0.3)


def test_disable_encryption(app):
    open_settings(app.driver, "Storage")
    click_button(app.driver, "Disable Encryption", within=".encryption-actions")
    fill(app.driver, "#decrypt-password", PASSWORD)
    click_button(app.driver, "Disable Encryption", within=".sub-modal-actions")

    wait_text(app.driver, ".status-value", "Not encrypted", timeout=60)
    assert app.query("SELECT count(*) FROM sys_transactions") == [[13]]
