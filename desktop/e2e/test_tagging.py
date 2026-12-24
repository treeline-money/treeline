"""Tagging by hand, and with a rule that also tags what's already there."""

from selenium.webdriver.common.by import By
from selenium.webdriver.common.keys import Keys

from helpers import click_button, fill, navigate_to, screenshot, wait_for, wait_text

SEED = {
    "accounts": [
        {"file": "checking.csv", "name": "Test Checking", "type": "depository"},
    ],
}

TAGS = "SELECT coalesce(array_to_string(tags, ','), '') FROM sys_transactions WHERE description = '{}'"


def test_tag_a_transaction(app):
    wait_for(app.driver, "aside.sidebar", timeout=60)
    navigate_to(app.driver, "transactions")

    row = wait_text(app.driver, '[role="option"]', "Electric Bill")
    row.find_element(By.CSS_SELECTOR, ".add-tag-placeholder").click()
    wait_for(app.driver, ".inline-row-editor input").send_keys("utilities" + Keys.ENTER)

    wait_text(app.driver, ".row-tags .tag", "utilities")
    screenshot(app.driver, "tagging-01-by-hand", delay_seconds=0.3)
    assert app.query(TAGS.format("Electric Bill")) == [["utilities"]]


def test_rule_tags_existing_transactions(app):
    navigate_to(app.driver, "transactions")
    wait_for(app.driver, ".manage-rules-btn").click()
    click_button(app.driver, "New Rule", within=".modal-overlay")

    fill(app.driver, "#rule-name", "Groceries at Whole Foods")
    fill(app.driver, "#rule-tags", "groceries")
    fill(app.driver, "#condition-input", "WHOLE FOODS")
    wait_text(app.driver, ".test-count", "matching transaction")
    box = app.driver.find_element(By.CSS_SELECTOR, ".checkbox-group input[type=checkbox]")
    if not box.is_selected():
        box.click()
    screenshot(app.driver, "tagging-02-rule", delay_seconds=0.3)
    click_button(app.driver, "Create Rule", within=".modal-overlay")

    wait_text(app.driver, ".row-tags .tag", "groceries")
    rows = app.query(TAGS.format("Whole Foods Market"))
    assert rows and all(tags == "groceries" for [tags] in rows), rows
