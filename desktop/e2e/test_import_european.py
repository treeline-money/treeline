"""Importing a European CSV: the app asks for the right number format."""

from helpers import click, click_button, fill, wait_gone, wait_text

SEED = {"imports": ["european.csv"]}


def test_a_wrong_number_format_is_pointed_out(app):
    driver = app.driver
    wait_text(driver, ".modal-overlay", "Files Ready to Import", timeout=60)
    click_button(driver, "Continue", within=".modal-overlay")
    click_button(driver, "Create New Account", within=".modal-overlay")
    fill(driver, '.add-account-form input[placeholder*="Home Equity"]', "Checking")
    click(driver, ".add-account-form .btn-primary")
    wait_text(driver, ".import-body", "Checking")
    click_button(driver, "Continue", within=".modal-overlay")

    error = wait_text(driver, ".import-error", "None of the rows can be read").text
    assert "Line 2" in error and "Try another one under Format" in error

    # The WebDriver plugin can't pick from a dropdown.
    driver.execute_script(
        "const e = document.getElementById('number-format'); e.value = 'eu';"
        "e.dispatchEvent(new Event('change', {bubbles: true}))"
    )
    wait_text(driver, ".preview-table", "Rent")
    wait_gone(driver, ".import-error")
    click_button(driver, "Import", within=".modal-actions")
    wait_text(driver, ".done-message", "Imported 3 transactions", timeout=60)
    assert app.query(
        "SELECT transaction_date::VARCHAR, amount::DOUBLE FROM sys_transactions ORDER BY 1"
    ) == [["2026-04-05", -1234.5], ["2026-04-06", -85.2], ["2026-04-13", 2500.0]]
