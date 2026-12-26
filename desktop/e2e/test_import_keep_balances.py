"""Importing a CSV without touching the account's balances."""

from helpers import click, click_button, fill, wait_text
from test_import_balances import BALANCES, BEFORE

SEED = {"sql": ["older_balances.sql"], "imports": ["checking.csv"]}


def test_only_the_transactions_are_imported(app):
    driver = app.driver
    wait_text(driver, ".modal-overlay", "Files Ready to Import", timeout=60)
    click_button(driver, "Continue", within=".modal-overlay")
    click(driver, ".account-option", "Checking")
    click_button(driver, "Continue", within=".modal-overlay")
    wait_text(driver, ".preview-table", "Trader Joes")
    fill(driver, "#anchor-balance", "1000")
    wait_text(driver, ".balance-changes", "will be replaced")
    click(driver, ".balance-changes label", "Correct my balances")
    wait_text(driver, ".balance-changes-table", "Keep")
    wait_text(driver, ".anchor-balance-section", "Your balances stay as they are")
    click_button(driver, "Import", within=".modal-actions")

    wait_text(driver, ".done-message", "Imported 13 transactions", timeout=60)
    assert "balance" not in driver.find_element("css selector", ".done-header").text
    assert app.query(BALANCES) == BEFORE
