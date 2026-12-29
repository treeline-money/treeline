"""A credit card's file: its signs are worked out, and the bank's categories become tags."""

from selenium.webdriver.common.by import By

from helpers import click, click_button, fill, screenshot, wait_text

SEED = {"imports": ["chase_card.csv"]}

CATEGORIES = "//label[contains(., \"Use the bank's categories as tags\")]/input"


def test_a_card_without_any_settings(app):
    driver = app.driver
    wait_text(driver, ".modal-overlay", "Files Ready to Import", timeout=60)
    click_button(driver, "Continue", within=".modal-overlay")
    click_button(driver, "Create New Account", within=".modal-overlay")
    fill(driver, '.add-account-form input[placeholder*="Home Equity"]', "Card")
    click(driver, ".add-account-form label", "Liability")
    click(driver, ".add-account-form .btn-primary")
    wait_text(driver, ".import-body", "Card")
    click_button(driver, "Continue", within=".modal-overlay")

    # Somebody without any tags yet gets the bank's.
    wait_text(driver, ".preview-table", "groceries")
    assert driver.find_element(By.XPATH, CATEGORIES).is_selected()
    screenshot(driver, "import-03-card", delay_seconds=0.3)
    click_button(driver, "Import", within=".modal-actions")
    wait_text(driver, ".done-message", "Imported 3 transactions", timeout=60)
    click_button(driver, "Done", within=".modal-actions")

    rows = app.query(
        "SELECT amount::DOUBLE, coalesce(array_to_string(tags, ','), '')"
        " FROM sys_transactions ORDER BY transaction_date"
    )
    assert rows == [[125.6, ""], [-84.5, "groceries"], [-41.1, "gas"]]
