"""Importing a CSV with the balance it ended on, and undoing that."""

from helpers import click, click_button, fill, wait_gone, wait_text

SEED = {"sql": ["older_balances.sql"], "imports": ["checking.csv"]}

BALANCES = (
    "SELECT snapshot_time::DATE::VARCHAR, balance::DOUBLE, source FROM sys_balance_snapshots ORDER BY 1"
)
BEFORE = [["2026-01-15", 5000.0, "manual"], ["2026-04-03", 4000.0, "sync"]]


def test_the_file_is_right_about_the_days_it_covers(app):
    driver = app.driver
    assert app.query(BALANCES) == BEFORE
    wait_text(driver, ".modal-overlay", "Files Ready to Import", timeout=60)
    click_button(driver, "Continue", within=".modal-overlay")
    click(driver, ".account-option", "Checking")
    click_button(driver, "Continue", within=".modal-overlay")
    wait_text(driver, ".preview-table", "Trader Joes")
    fill(driver, "#anchor-balance", "1000")
    wait_text(driver, ".preview-table", "Balance")
    # What's replaced is shown beforehand, with what it becomes.
    change = wait_text(driver, ".balance-changes-table tbody tr", "2026-04-03").text
    assert "$4,000.00" in change and "(sync)" in change and "REPLACE" in change.upper()
    assert "2026-01-15" not in wait_text(driver, ".balance-changes", "1 balance").text
    click(driver, ".balance-changes label")
    wait_text(driver, ".balance-changes", "Your balances stay as they are")
    click(driver, ".balance-changes label")
    wait_text(driver, ".balance-changes", "1 balance doesn't agree")
    click_button(driver, "Import", within=".modal-actions")
    wait_text(driver, ".done-message", "Imported 13 transactions", timeout=60)

    wait_text(driver, ".import-done", "1 balance that didn't agree with the file was replaced")

    after = app.query(BALANCES)
    assert after[0] == BEFORE[0], "from before the file"
    assert {source for _, _, source in after[1:]} == {"backfill"}
    calculated = {day: balance for day, balance, _ in after[1:]}
    assert len(calculated) == len(after) - 1, "one balance a day"
    assert calculated["2026-04-15"] == 1000
    assert calculated["2026-04-14"] == 1095.25
    assert min(calculated) == "2026-04-01" and calculated["2026-04-03"] != 4000


def test_undoing_an_import_brings_the_balances_back(app):
    click_button(app.driver, "Undo Import", within=".import-done")
    wait_gone(app.driver, ".import-done")
    assert app.query("SELECT count(*) FROM sys_transactions") == [[0]]
    assert app.query(BALANCES) == BEFORE
