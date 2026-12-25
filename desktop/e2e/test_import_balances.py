"""Importing a CSV with the balance it ended on, and undoing that."""

from helpers import click, click_button, fill, wait_gone, wait_text

SEED = {"sql": ["older_balances.sql"], "imports": ["checking.csv"]}

BALANCES = (
    "SELECT snapshot_time::DATE::VARCHAR, balance::DOUBLE, source FROM sys_balance_snapshots ORDER BY 1"
)
BEFORE = [["2026-01-15", 5000.0, "manual"], ["2026-04-03", 4000.0, "sync"]]


def test_an_ending_balance_fills_in_only_whats_missing(app):
    driver = app.driver
    assert app.query(BALANCES) == BEFORE
    wait_text(driver, ".modal-overlay", "Files Ready to Import", timeout=60)
    click_button(driver, "Continue", within=".modal-overlay")
    click(driver, ".account-option", "Checking")
    click_button(driver, "Continue", within=".modal-overlay")
    wait_text(driver, ".preview-table", "Trader Joes")
    fill(driver, "#anchor-balance", "1000")
    wait_text(driver, ".preview-table", "Balance")
    click_button(driver, "Import", within=".modal-actions")
    wait_text(driver, ".done-message", "Imported 13 transactions", timeout=60)

    after = app.query(BALANCES)
    assert [b for b in after if b[2] != "backfill"] == BEFORE
    calculated = {day: balance for day, balance, source in after if source == "backfill"}
    assert calculated["2026-04-15"] == 1000
    assert calculated["2026-04-14"] == 1095.25
    assert min(calculated) == "2026-04-01" and "2026-04-03" not in calculated


def test_undoing_an_import_removes_its_balances(app):
    click_button(app.driver, "Undo Import", within=".import-done")
    wait_gone(app.driver, ".import-done")
    assert app.query("SELECT count(*) FROM sys_transactions") == [[0]]
    assert app.query(BALANCES) == BEFORE
