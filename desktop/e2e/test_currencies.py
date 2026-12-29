"""Accounts in different currencies: each amount in its own, and never added together."""

import re

import pytest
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
    wait_until,
)
from test_accounts import fill_form
from test_transactions import menu

SEED = {"sql": ["currencies.sql"], "plugins": ["net-worth"]}

MODAL = ".modal-overlay"
CURRENCY = ".add-account-form select"


def plain(text):
    """Some languages put a special space in front of the symbol."""
    return re.sub(r"\s+", " ", text)


def shown(driver, css):
    return [plain(e.text) for e in driver.find_elements(By.CSS_SELECTOR, css)]


def in_list(driver):
    """What the list of accounts says each one has."""
    rows = driver.find_elements(By.CSS_SELECTOR, ".account-list .row")
    return {
        row.find_element(By.CSS_SELECTOR, ".row-name").text: plain(row.find_element(By.CSS_SELECTOR, ".row-balance").text)
        for row in rows
    }


def open_account(driver, name):
    click(driver, ".account-list .row", name)
    wait_text(driver, ".detail-name", name)


def choose(driver, css, value):
    driver.execute_script(
        "const c = document.querySelector(arguments[0]); c.value = arguments[1];"
        "c.dispatchEvent(new Event('change', {bubbles: true}))", css, value)


def in_database(app, name):
    return app.query(f"SELECT currency FROM sys_accounts WHERE name = '{name}'")[0][0]


def settings_currency(driver, code):
    open_settings(driver, "General")
    wait_for(driver, ".currency-select")
    choose(driver, ".currency-select", code)
    wait_text(driver, "body", "Currency updated")
    close_settings(driver)


def test_each_account_has_its_own_currency(app):
    driver = app.driver
    navigate_to(driver, "accounts")
    wait_text(driver, ".row", "Nubank")
    assert in_list(driver) == {
        "Checking": "$1,000.00",
        "Card": "$300.00",
        "Nubank": "R$10,000.50",
        "N26": "€5,000.00",
        # It can't be mistaken for US dollars
        "Tangerine": "CA$2,500.00",
        "Tokyo": "¥750,000.00",
        # Points aren't a currency. In SimpleFIN, they have a web address.
        "Miles": "42,000.00 flight-miles",
    }


def test_so_does_everything_about_an_account(app):
    driver = app.driver
    open_account(driver, "Nubank")
    wait_text(driver, ".detail-balance", "R$10,000.50")
    wait_text(driver, ".snapshot-balance", "R$9,000.00")
    assert shown(driver, ".snapshot-balance") == ["R$10,000.50", "R$9,000.00"]

    click(driver, ".snapshots-btn", "+ Add Balance")
    wait_text(driver, ".current-value", "R$10,000.50")
    assert shown(driver, f"{MODAL} .input-prefix") == ["R$"]
    fill(driver, "#balance-input", "11000")
    click_button(driver, "Save", within=MODAL)
    wait_text(driver, ".detail-balance", "R$11,000.00")

    click(driver, ".snapshots-btn", "Recalculate")
    wait_for(driver, "#balance-input")
    assert shown(driver, f"{MODAL} .input-prefix") == ["R$"]
    fill(driver, "#balance-input", "11000")
    click_button(driver, "Preview", within=MODAL)
    wait_text(driver, ".preview-table", "R$")
    amounts = shown(driver, ".balance-cell") + shown(driver, ".change-value")
    amounts = [a for a in amounts if a != "—"]
    assert amounts and all("R$" in a for a in amounts), amounts
    click(driver, f"{MODAL} .close-btn")
    wait_gone(driver, MODAL)


def in_transactions(driver):
    rows = driver.find_elements(By.CSS_SELECTOR, '[role="option"]')
    return {
        row.find_element(By.CSS_SELECTOR, ".row-desc").text.strip(): plain(row.find_element(By.CSS_SELECTOR, ".amount-text").text)
        for row in rows
    }


def tick(driver, *names):
    for name in names:
        wait_text(driver, '[role="option"]', name).find_element(By.CSS_SELECTOR, ".row-checkbox").click()


def stats(driver):
    labels, values = shown(driver, ".stat-label"), shown(driver, ".stat-value")
    return list(zip(labels, values))


def test_transactions_have_the_currency_of_their_account(app):
    driver = app.driver
    navigate_to(driver, "transactions")
    wait_text(driver, '[role="option"]', "Padaria")
    assert in_transactions(driver) == {
        "Salary": "R$1,000.50",
        "Padaria": "-R$45.90",
        "Diner": "-$12.30",
        "Bakery": "-$7.70",
        "Hardware": "-CA$20.00",
    }
    wait_text(driver, ".desc-text, .row-desc", "Padaria").click()
    wait_text(driver, ".txn-details", "-R$45.90")


def test_only_amounts_in_the_same_currency_are_added_up(app):
    driver = app.driver
    tick(driver, "Diner", "Bakery")
    wait_text(driver, ".selection-badge", "2")
    assert stats(driver) == [("Sum", "-$20.00"), ("Average", "-$10.00"), ("Min", "-$12.30"), ("Max", "-$7.70")]
    tick(driver, "Padaria", "Salary", "Hardware")
    wait_text(driver, ".selection-badge", "5")
    assert stats(driver) == [("Sum", "R$954.60"), ("Sum", "-CA$20.00"), ("Sum", "-$20.00")]
    tick(driver, "Diner", "Bakery", "Hardware")
    wait_text(driver, ".selection-badge", "2")
    assert stats(driver)[:2] == [("Sum", "R$954.60"), ("Average", "R$477.30")]
    tick(driver, "Padaria", "Salary")
    wait_gone(driver, ".selection-badge")


def test_splitting_deleting_and_adding_know_the_currency(app):
    driver = app.driver
    menu(driver, "Hardware", "Split")
    wait_text(driver, f"{MODAL} .txn-preview-amount", "-CA$20.00")
    for field, amount in zip(driver.find_elements(By.CSS_SELECTOR, ".split-amount"), ["-15", "-5"]):
        field.send_keys(amount)
    wait_text(driver, ".split-summary", "Total: -CA$20.00 | Remaining: CA$0.00")
    click_button(driver, "Split", within=f"{MODAL} .modal-actions")
    wait_gone(driver, MODAL)
    wait_text(driver, ".amount-text", "-CA$15.00")
    wait_text(driver, ".amount-text", "-CA$5.00")

    menu(driver, "Padaria", "Delete")
    wait_text(driver, f"{MODAL} .txn-preview-amount", "-R$45.90")
    click_button(driver, "Cancel", within=MODAL)
    wait_gone(driver, MODAL)

    app.tl("query", "--allow-writes", "INSERT INTO sys_transactions (transaction_id, account_id, amount, description, "
           "transaction_date, posted_date) VALUES (uuid(), 'eur', -3.5, 'Kaffee', '2026-04-02', '2026-04-02')")
    app.restart()
    navigate_to(app.driver, "transactions")
    wait_text(app.driver, '[role="option"]', "Kaffee")
    assert in_transactions(app.driver)["Kaffee"] == "-€3.50"
    navigate_to(app.driver, "accounts")


def test_the_currency_can_be_changed(app):
    driver = app.driver
    before = app.query("SELECT balance::VARCHAR FROM sys_balance_snapshots ORDER BY 1")
    open_account(driver, "N26")
    click(driver, ".action-btn", "Edit")
    wait_for(driver, CURRENCY)
    assert driver.execute_script(f"return document.querySelector('{CURRENCY}').value") == "EUR"
    choose(driver, CURRENCY, "GBP")
    click_button(driver, "Save", within=MODAL)
    wait_text(driver, ".detail-balance", "£5,000.00")
    assert in_database(app, "N26") == "GBP"

    # Changing something else leaves it alone.
    click(driver, ".action-btn", "Edit")
    fill_form(driver, nickname="Berlin")
    click_button(driver, "Save", within=MODAL)
    wait_text(driver, ".detail-name", "Berlin")
    assert in_database(app, "N26") == "GBP"
    # It's what the amounts are in. They're the same as before.
    assert app.query("SELECT balance::VARCHAR FROM sys_balance_snapshots ORDER BY 1") == before


def test_one_that_isnt_in_the_list_stays(app):
    app.tl("query", "--allow-writes", "UPDATE sys_accounts SET currency = 'CZK' WHERE name = 'Tokyo'")
    app.restart()
    driver = app.driver
    navigate_to(driver, "accounts")
    wait_text(driver, ".row-balance", "CZK")
    open_account(driver, "Tokyo")
    click(driver, ".action-btn", "Edit")
    wait_for(driver, CURRENCY)
    fill_form(driver, nickname="Prague")
    click_button(driver, "Save", within=MODAL)
    wait_text(driver, ".detail-name", "Prague")
    assert in_database(app, "Tokyo") == "CZK"


def test_the_bank_decides_about_its_accounts(app):
    driver = app.driver
    open_account(driver, "Miles")
    click(driver, ".action-btn", "Edit")
    wait_text(driver, ".add-account-form", "Set by your bank")
    assert not driver.find_elements(By.CSS_SELECTOR, CURRENCY)
    fill_form(driver, nickname="Air miles")
    click_button(driver, "Save", within=MODAL)
    wait_text(driver, ".detail-name", "Air miles")
    assert in_database(app, "Miles") == "https://www.example.com/flight-miles"


def test_a_new_account_can_have_another_one(app):
    driver = app.driver
    click_button(driver, "+ Add Account")
    fill_form(driver, "Checking or savings", name="Dublin", balance="1,234.56")
    # The one from Settings, until somebody changes it
    assert driver.execute_script(f"return document.querySelector('{CURRENCY}').value") == "USD"
    choose(driver, CURRENCY, "EUR")
    click(driver, ".form-actions .btn-primary")
    wait_text(driver, ".detail-balance", "€1,234.56")
    assert in_database(app, "Dublin") == "EUR"


def test_somebody_with_another_currency_in_settings(app):
    """Amounts are written the way they're used to, and US dollars don't look like theirs."""
    driver = app.driver
    settings_currency(driver, "EUR")
    navigate_to(driver, "accounts")
    wait_until("euros", lambda: in_list(driver).get("Dublin") == "1.234,56 €")
    amounts = in_list(driver)
    assert amounts["Nubank"] == "11.000,00 R$"
    assert amounts["Checking"] == "1.000,00 $"
    assert amounts["Tangerine"] == "2.500,00 CA$"
    settings_currency(driver, "CAD")
    wait_until("Canadian dollars", lambda: in_list(driver).get("Tangerine") == "$2,500.00")
    assert in_list(driver)["Checking"] == "US$1,000.00"
    settings_currency(driver, "USD")
    wait_until("US dollars", lambda: in_list(driver).get("Tangerine") == "CA$2,500.00")


def test_net_worth_has_a_total_for_each(app):
    driver = app.driver
    navigate_to(driver, "net-worth")
    wait_text(driver, ".nw-currency", "BRL")
    totals = dict(zip(shown(driver, ".nw-currency-code"), shown(driver, ".nw-currency-net")))
    assert list(totals) == ["USD", "BRL", "CAD", "CZK", "EUR", "GBP", "flight-miles"]
    assert totals["USD"] == "$700.00"
    assert totals["BRL"] == "R$11,000.00"
    assert totals["GBP"] == "£5,000.00"
    assert shown(driver, ".nw-big") == ["$700.00"]

    click(driver, ".nw-currency", "BRL")
    wait_text(driver, ".nw-big", "R$11,000.00")
    names = shown(driver, ".nw-bd-row-name")
    assert len(names) == 1 and names[0].startswith("Nubank")
    assert all("R$" in a for a in shown(driver, ".nw-bd-row-val") + shown(driver, ".nw-bd-side-total"))

    # It's remembered.
    navigate_to(driver, "accounts")
    navigate_to(driver, "net-worth")
    wait_text(driver, ".nw-big", "R$11,000.00")


@pytest.mark.parametrize("settings", ["EUR", "USD"])
def test_with_one_currency_theres_nothing_to_choose(app, settings):
    settings_currency(app.driver, settings)
    app.tl("query", "--allow-writes", f"UPDATE sys_accounts SET currency = '{settings}'")
    app.restart()
    driver = app.driver
    navigate_to(driver, "net-worth")
    wait_text(driver, ".nw-big", {"EUR": "€", "USD": "$"}[settings])
    assert not driver.find_elements(By.CSS_SELECTOR, ".nw-currency")
    accounts = app.query("SELECT count(*) FROM sys_accounts")[0][0]
    wait_text(driver, ".view-sub", f"Derived from {accounts} connected accounts ·")
