"""Importing a European CSV: the number format is found, and a wrong one pointed out."""

from helpers import click, click_button, fill, wait_gone, wait_text

SEED = {"imports": ["european.csv"]}


def choose_format(driver, value):
    # The WebDriver plugin can't pick from a dropdown.
    driver.execute_script(
        "const e = document.getElementById('number-format'); e.value = arguments[0];"
        "e.dispatchEvent(new Event('change', {bubbles: true}))",
        value,
    )


def test_a_wrong_number_format_is_pointed_out(app):
    driver = app.driver
    wait_text(driver, ".modal-overlay", "Files Ready to Import", timeout=60)
    click_button(driver, "Continue", within=".modal-overlay")
    click_button(driver, "Create New Account", within=".modal-overlay")
    fill(driver, '.add-account-form input[placeholder*="Home Equity"]', "Checking")
    click(driver, ".add-account-form .btn-primary")
    wait_text(driver, ".import-body", "Checking")
    click_button(driver, "Continue", within=".modal-overlay")

    wait_text(driver, ".preview-table", "Rent")
    choose_format(driver, "us")
    error = wait_text(driver, ".import-error", "None of the rows can be read").text
    assert "Line 2" in error and "Try another one under Format" in error

    choose_format(driver, "eu")
    wait_text(driver, ".preview-table", "Rent")
    wait_gone(driver, ".import-error")
    click_button(driver, "Import", within=".modal-actions")
    wait_text(driver, ".done-message", "Imported 3 transactions", timeout=60)
    assert app.query(
        "SELECT transaction_date::VARCHAR, amount::DOUBLE FROM sys_transactions ORDER BY 1"
    ) == [["2026-04-05", -1234.5], ["2026-04-06", -85.2], ["2026-04-13", 2500.0]]
