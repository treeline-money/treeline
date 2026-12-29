"""Adding and changing accounts and their balances, and what's stored."""

import json
import os
from datetime import date

from selenium.webdriver.common.by import By

from helpers import (
    click,
    click_button,
    close_settings,
    fill,
    navigate_to,
    open_settings,
    wait_for,
    wait_gone,
    wait_text,
)

SEED = {"sql": ["cards.sql"]}

MODAL = ".modal-overlay"
ACCOUNTS = """
SELECT name, nickname, institution_name, account_type, classification, currency, is_manual, external_ids::VARCHAR
FROM sys_accounts ORDER BY name"""
BALANCES = """
SELECT a.name, s.balance::DOUBLE, s.snapshot_time::VARCHAR, s.source
FROM sys_balance_snapshots s JOIN sys_accounts a USING (account_id) ORDER BY ALL"""


def state(app, step):
    accounts, balances = app.query(ACCOUNTS), app.query(BALANCES)
    if path := os.environ.get("SAVE_STATE"):  # to compare two versions
        with open(path, "a") as f:
            f.write(json.dumps([step, accounts, balances], indent=1) + "\n")
    return {name: rest for name, *rest in accounts}, [[name, balance] for name, balance, *_ in balances]


def fill_form(driver, kind=None, **fields):
    """`kind`: which button to press, such as "Credit card". Not for one that has a type."""
    if kind:
        click(driver, ".add-account-form .kind", kind)
    if driver.find_elements(By.CSS_SELECTOR, ".add-account-form .more"):
        click(driver, ".add-account-form .more")
    inputs = driver.find_elements(By.CSS_SELECTOR, ".add-account-form input:not([type=radio])")
    names = ["name", "balance", "nickname", "institution", "type"]
    if len(inputs) < len(names):  # Editing
        names.remove("balance")
    for name, field in zip(names, inputs):
        if name in fields:
            field.clear()
            field.send_keys(fields[name])


def open_account(driver, name):
    click(driver, ".row", name)
    wait_text(driver, ".detail-name", name)


def test_adding(app):
    driver = app.driver
    navigate_to(driver, "accounts")
    click_button(driver, "+ Add Account")
    fill_form(driver, name="Mom's house", institution="O'Neill & Co", type="property", balance="250,000.50")
    click(driver, ".form-actions .btn-primary")
    wait_text(driver, ".detail-name", "Mom's house")
    accounts, balances = state(app, "add")
    assert accounts["Mom's house"][:6] == [None, "O'Neill & Co", "property", "asset", "USD", True]
    assert ["Mom's house", 250000.5] in balances
    wait_text(driver, ".snapshot-date", date.today().isoformat())


def test_a_balance_that_isnt_clear_is_refused(app):
    driver = app.driver
    click_button(driver, "+ Add Account")
    fill_form(driver, "Checking or savings", name="Euro", balance="12,50")
    click(driver, ".form-actions .btn-primary")
    wait_text(driver, "body", "isn't an amount")
    click(driver, ".form-actions .btn-secondary")
    accounts, _ = state(app, "unclear balance")
    assert "Euro" not in accounts


def test_adding_without_a_balance(app):
    driver = app.driver
    click_button(driver, "+ Add Account")
    fill_form(driver, "Something else", name="Plain")
    click(driver, ".form-actions .btn-primary")
    wait_text(driver, ".detail-name", "Plain")
    accounts, balances = state(app, "add plain")
    assert accounts["Plain"][3:6] == ["asset", "USD", True]
    assert not [b for b in balances if b[0] == "Plain"]


def test_editing(app):
    driver = app.driver
    open_account(driver, "Mom's house")
    click(driver, ".action-btn", "Edit")
    fill_form(driver, name="Mom's flat", nickname="The \"flat\"", institution=" ", type="loan")
    driver.find_elements(By.CSS_SELECTOR, ".add-account-form input[type=radio]")[1].click()
    click(driver, ".form-actions .btn-primary")
    wait_gone(driver, MODAL)
    accounts, _ = state(app, "edit")
    assert accounts["Mom's flat"][:4] == ["The \"flat\"", None, "loan", "liability"]
    assert "Mom's house" not in accounts


def test_balances(app):
    driver = app.driver
    open_account(driver, "Overdrawn")
    click(driver, ".snapshots-btn", "Add Balance")
    fill(driver, "#balance-input", "12.5")
    driver.execute_script(
        "const d = document.querySelector('#date-input'); d.value = '2026-05-01'; d.dispatchEvent(new Event('input', {bubbles: true}))"
    )
    click_button(driver, "Save Balance", within=MODAL)
    wait_gone(driver, "#balance-input")
    wait_text(driver, ".snapshot-row", "$12.50")
    _, balances = state(app, "balance")
    assert [b for n, b in balances if n == "Overdrawn"] == [-50, 12.5]
    row = wait_text(driver, ".snapshot-row", "$12.50")
    row.find_element(By.CSS_SELECTOR, ".snapshot-delete").click()
    wait_gone(driver, ".snapshot-row:nth-child(2)")
    _, balances = state(app, "delete balance")
    assert [b for n, b in balances if n == "Overdrawn"] == [-50]


def test_an_error_says_why(app):
    driver = app.driver
    open_account(driver, "Plain")
    click(driver, ".snapshots-btn", "Recalculate")
    fill(driver, "#balance-input", "100")
    app.tl("query", "--allow-writes", "DELETE FROM sys_accounts WHERE name = 'Plain'")
    click_button(driver, "Preview", within=MODAL)
    wait_text(driver, ".error-message", "Account not found")
    click_button(driver, "Cancel", within=MODAL)


def test_a_new_account_has_the_currency_from_settings(app):
    driver = app.driver
    open_settings(driver, "General")
    wait_for(driver, ".currency-select")
    driver.execute_script(
        "const c = document.querySelector('.currency-select'); c.value = 'EUR'; c.dispatchEvent(new Event('change', {bubbles: true}))"
    )
    wait_text(driver, "body", "Currency updated")
    close_settings(driver)
    click_button(driver, "+ Add Account")
    fill_form(driver, "Checking or savings", name="Sparkonto", balance="1,234.56")
    click(driver, ".form-actions .btn-primary")
    wait_text(driver, ".detail-name", "Sparkonto")
    accounts, balances = state(app, "add in euros")
    assert accounts["Sparkonto"][4] == "EUR"
    assert ["Sparkonto", 1234.56] in balances
