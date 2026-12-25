"""Importing a CSV with duplicates and with rows that can't be read: the app
tells them apart, and says where to look."""

from helpers import click, click_button, wait_text

# The file has the account's 13 transactions, a new one, and then a date that
# doesn't exist (line 16) and an amount without a number.
SEED = {
    "accounts": [{"file": "checking.csv", "name": "Checking", "type": "depository"}],
    "imports": ["unreadable_rows.csv"],
}


def test_unreadable_rows_arent_called_duplicates(app):
    driver = app.driver
    wait_text(driver, ".modal-overlay", "Files Ready to Import", timeout=60)
    click_button(driver, "Continue", within=".modal-overlay")
    click(driver, ".account-option", "Checking")
    click_button(driver, "Continue", within=".modal-overlay")

    before = wait_text(driver, ".preview-section .unreadable", "2 rows can't be read")
    assert "Line 16" in before.text
    click_button(driver, "Import", within=".modal-actions")

    wait_text(driver, ".done-message", "Imported 1 transaction", timeout=60)
    wait_text(driver, ".import-done", "13 duplicates skipped")
    done = wait_text(driver, ".import-done .unreadable", "2 rows couldn't be read")
    assert "Line 16" in done.text
    # The day in the file, in every time zone
    wait_text(driver, ".done-details", "Apr 16, 2026")
    assert app.query("SELECT count(*) FROM sys_transactions") == [[14]]
