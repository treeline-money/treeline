"""Plugins: their numbers, and that nothing is lost by accident. Goals and currencies have tests of their own."""

import datetime as dt
import time

import pytest
from selenium.webdriver.common.by import By
from selenium.webdriver.common.keys import Keys

import plugin_data
from test_accounts import fill_form
from helpers import click, click_button, fill, navigate_to, press, screenshot, wait_for, wait_gone, wait_text, wait_until

SEED = {"plugins": ["budget", "subscriptions", "cashflow", "emergency-fund", "net-worth"]}
VIEWS = {
    "budget": ".budget-view", "subscriptions": ".subscriptions-view", "cashflow-view": ".cashflow-view",
    "emergency-fund": ".emergency-fund-view", "net-worth": ".nw-view",
}
TODAY = plugin_data.TODAY
THIS, LAST = (plugin_data.month(back).strftime("%Y-%m") for back in (0, 1))
soon = TODAY + dt.timedelta(days=5)


def seed():
    rows = []
    add = lambda day, amount, what, *tags: rows.append((day, amount, what, list(tags)))
    # 1,000 a month in each of the last six, and nothing in the one with the holiday
    for back in range(1, 7):
        if back != 3:
            add(plugin_data.month(back).replace(day=10), -1000, "Rent", "rent")
    add(plugin_data.month(0), -40, "Coffee")
    # The bank writes it in different ways. It's still one subscription.
    for back, name in enumerate(["NETFLIX.COM LOS GATOS", "Netflix.com CA", "NETFLIX.COM LOS GATOS", "Netflix.com CA"]):
        add(TODAY - dt.timedelta(days=30 * back + 1), -15.49, name)
    add(TODAY - dt.timedelta(days=3), -4, "NETFLIX.COM LOS GATOS")
    for back in range(4):  # Stopped half a year ago
        add(TODAY - dt.timedelta(days=30 * back + 200), -55, "Old gym")
    # More came back than was spent
    add(plugin_data.month(1).replace(day=3), -100, "Shoes", "clothes")
    add(plugin_data.month(1).replace(day=5), 250, "Shoes: refund", "clothes")
    values = ", ".join(
        f"('t{n}', 'chk', {amount}, '{what}', '{day}', '{day}', {tags if tags else 'NULL'})"
        for n, (day, amount, what, tags) in enumerate(rows)
    )
    return f"""
        INSERT INTO sys_accounts (account_id, name, nickname, account_type, classification, currency)
          VALUES ('chk', 'Checking', '', 'checking', 'asset', 'USD');
        INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source)
          VALUES (uuid(), 'chk', 5000, '{TODAY}', 'sync');
        INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date, tags)
          VALUES {values};
        INSERT INTO plugin_budget.categories (category_id, month, type, name, expected, tags, sort_order, updated_at) VALUES
          ('c0', '{LAST}', 'expense', 'Clothes', 200, ['clothes'], 0, '2026-01-01'),
          ('r0', '{LAST}', 'expense', 'Rent', 1100, ['rent'], 1, '2026-01-01'),
          ('f0', '{LAST}', 'expense', 'Fun', 50, ['fun'], 2, '2026-01-01');
        INSERT INTO plugin_budget.rollovers (rollover_id, source_month, from_category, to_category, to_month, amount) VALUES
          ('ro1', '{LAST}', 'Rent', 'Rent', '{THIS}', 60), ('ro2', '{LAST}', 'Rent', 'Fun', '{THIS}', 40);
        INSERT INTO plugin_cashflow.scheduled (id, series_id, description, amount, date) VALUES
          ('one', NULL, 'Dentist', -80, '{soon}'), ('s1', 'pay', 'Salary', 2000, '{soon + dt.timedelta(days=1)}'),
          ('s2', 'pay', 'Salary', 2000, '{soon + dt.timedelta(days=15)}')"""


@pytest.fixture(scope="module", autouse=True)
def data(app):
    for view, css in VIEWS.items():
        navigate_to(app.driver, view)
        wait_for(app.driver, css)
    count = lambda: app.query("SELECT count(*) FROM plugin_emergency_fund.config")[0][0]
    wait_until("a fund", lambda: count() == 1)
    app.stop()
    path = app.dir / "seed.sql"
    path.write_text(seed(), encoding="utf-8")
    app.tl("query", "--allow-writes", "--file", str(path))
    app.start()


def text(driver, css):
    return driver.find_element(By.CSS_SELECTOR, css).text


def rows(app, table):
    return app.query(f"SELECT COLUMNS(c -> c NOT IN ('created_at')) FROM {table} ORDER BY ALL")


# Emergency fund

def untagged(app):
    return app.query(f"""SELECT sum(-amount)::DOUBLE FROM transactions WHERE amount < 0 AND tags IS NULL
        AND transaction_date >= '{plugin_data.month(6)}' AND transaction_date < '{plugin_data.month(0)}'""")[0][0]


def test_expenses_are_those_of_whole_months(app):
    """5,000 in six months, also the one without any. This month isn't over yet."""
    navigate_to(app.driver, "emergency-fund")
    wait_text(app.driver, ".calc-panel", "Monthly Expenses")
    screenshot(app.driver, "plugin-emergency-fund")
    five = 5 * 1000 + 100  # and the shoes
    expected = f"${(five + untagged(app)) / 6:,.2f}/mo"
    assert expected in text(app.driver, ".emergency-fund-view")


def test_without_a_tag_the_rest_still_counts(app):
    """Also what has no tags at all: SQL doesn't know whether "rent" is in nothing."""
    driver = app.driver
    total = ".calc-panel:nth-child(2) .panel-total"
    before = text(driver, total)
    click(driver, ".expense-row-main", "rent")
    wait_until("less", lambda: text(driver, total) != before)
    print("WITHOUT RENT", text(driver, total))
    rest = 100 + untagged(app)
    assert text(driver, total) == f"${rest / 6:,.2f}/mo"


def test_two_clicks_in_a_row_both_count(app):
    driver = app.driver
    driver.execute_script("document.querySelectorAll('.expense-row input').forEach((box) => box.click())")
    excluded = lambda: app.query("SELECT excluded_tags::VARCHAR FROM plugin_emergency_fund.config")[0][0]
    wait_until("both", lambda: "clothes" in excluded() and "untagged" in excluded() and "rent" not in excluded())


# Subscriptions

def test_a_subscription_has_all_its_charges(app):
    driver = app.driver
    navigate_to(driver, "subscriptions")
    wait_for(driver, ".merchant-name")
    row = next(r for r in driver.find_elements(By.CSS_SELECTOR, ".table tbody tr") if "Rent" in r.text)
    assert "monthly" in row.text.lower(), "Also if it was skipped once"
    assert "$12,000.00" in row.text
    row = next(r for r in driver.find_elements(By.CSS_SELECTOR, ".table tbody tr") if "netflix" in r.text.lower())
    row.click()
    wait_until("four charges", lambda: len(driver.find_elements(By.CSS_SELECTOR, ".transaction-row")) == 4)
    assert "$4.00" not in text(driver, ".transactions-list")
    screenshot(driver, "plugin-subscriptions")


def test_the_sql_can_be_run(app):
    driver = app.driver
    click(driver, ".sql-link")
    editor = wait_for(driver, ".cm-content, .monaco-editor, textarea")
    wait_until("the query", lambda: "base_transactions" in driver.execute_script("return document.body.innerText"))
    click_button(driver, "Run")
    wait_until("rows", lambda: "ytd_cost" in driver.execute_script("return document.body.innerText").lower()
               and "old gym" in driver.execute_script("return document.body.innerText").lower())
    screenshot(driver, "plugin-subscriptions-sql")


# Cash flow

def test_suggests_what_still_goes_on(app):
    driver = app.driver
    navigate_to(driver, "cashflow-view")
    wait_text(driver, ".cashflow-view", "Dentist")
    screenshot(driver, "plugin-cashflow")
    click(driver, ".add-btn")
    names = [e.text.lower() for e in driver.find_elements(By.CSS_SELECTOR, ".suggestion-desc")]
    assert any("netflix" in n for n in names) and not any("gym" in n for n in names)
    click(driver, ".suggestion-item", "~monthly")
    assert driver.find_element(By.CSS_SELECTOR, ".modal-form input[type=text]").get_attribute("value") == "Rent"
    start = driver.find_element(By.CSS_SELECTOR, "input[type=month]").get_attribute("value")
    assert start == (THIS if TODAY.day <= 10 else plugin_data.month(-1).strftime("%Y-%m")), "The next 10th"
    click_button(driver, "Cancel", within=".modal")


def test_deleting_from_the_plan_asks_first(app):
    driver = app.driver
    left = lambda: {r[0] for r in app.query("SELECT id FROM plugin_cashflow.scheduled")}
    driver.execute_script("document.querySelector('.cashflow-view').focus()")
    click(driver, ".table-row", "Dentist")
    press(driver, "d")
    wait_text(driver, ".ask", "Delete this item?")
    press(driver, Keys.ESCAPE)
    wait_gone(driver, ".ask")
    assert left() == {"one", "s1", "s2"}
    keys = lambda **event: driver.execute_script("""document.querySelector('.cashflow-view').dispatchEvent(
        new KeyboardEvent('keydown', {...arguments[0], bubbles: true}))""", event)
    keys(key="a", metaKey=True)
    assert not driver.find_elements(By.CSS_SELECTOR, ".modal"), "Cmd+A isn't 'add'"
    click(driver, ".table-row", "Salary")
    keys(key="D", shiftKey=True)
    wait_text(driver, ".ask", "All 2 times")
    screenshot(driver, "plugin-cashflow-delete")
    click(driver, ".ask-yes")
    wait_until("no salary", lambda: left() == {"one"})


# Budget

def test_a_refund_rolls_over_too(app):
    """200 planned, and 150 more came back than was spent: 350 left."""
    driver = app.driver
    navigate_to(driver, "budget")
    wait_text(driver, ".copy-from-previous", "No budget configured")
    click_button(driver, "Copy", within=".copy-actions")
    wait_text(driver, ".modal-title", "Rollovers")
    amounts = [float(e.get_attribute("value")) for e in driver.find_elements(By.CSS_SELECTOR, ".copy-rollover-input")]
    assert amounts[0] == 350
    click_button(driver, "Cancel", within=".modal")


def test_a_refund_makes_the_total_less(app):
    driver = app.driver
    click(driver, ".month-nav .nav-btn")
    wait_text(driver, ".row-name", "Clothes")
    screenshot(driver, "plugin-budget")
    click(driver, ".context-menu, .row-name", "Clothes")
    press(driver, Keys.ENTER)
    wait_text(driver, ".modal-footer", "2 transactions")
    assert "Total: -$150.00" in text(driver, ".modal-footer")
    click(driver, "[aria-label=Close]")


def test_new_data_doesnt_go_to_another_month(app):
    """It's looking at last month. Every plugin loads its data again after a new account, or a sync."""
    driver = app.driver
    last_month = f"{plugin_data.month(1):%b %Y}"
    navigate_to(driver, "budget")
    wait_until("a month", lambda: text(driver, ".budget-view .current-month"))
    if text(driver, ".current-month") != last_month:
        click(driver, ".month-nav .nav-btn")
    wait_text(driver, ".row-name", "Clothes")
    navigate_to(driver, "accounts")
    click_button(driver, "+ Add Account")
    fill_form(driver, "Checking or savings", name="Piggy bank", balance="5")
    click(driver, ".form-actions .btn-primary")
    wait_text(driver, ".detail-name", "Piggy bank")
    navigate_to(driver, "budget")
    time.sleep(2)  # Long enough to go wrong
    assert text(driver, ".current-month") == last_month
    wait_text(driver, ".row-name", "Clothes")


def test_only_whats_changed_is_written(app):
    driver = app.driver
    others = lambda: [r for r in rows(app, "plugin_budget.categories") if r[0] in ("c0", "f0")]
    before = others()
    click(driver, ".row-name", "Rent")
    press(driver, "e")
    fill(driver, ".modal input[type=text]", "Home")
    click_button(driver, "Save", within=".modal")
    wait_text(driver, ".row-name", "Home")
    assert others() == before
    assert {tuple(r) for r in app.query("SELECT rollover_id, from_category, to_category FROM plugin_budget.rollovers")} \
        == {("ro1", "Home", "Rent"), ("ro2", "Home", "Fun")}, "What it rolls over goes along"


def test_all_rollovers_are_there_to_edit(app):
    driver = app.driver
    click(driver, ".rollover-edit-btn")
    wait_text(driver, ".modal-title", "Rollovers")
    amounts = [e.get_attribute("value") for e in driver.find_elements(By.CSS_SELECTOR, ".copy-rollover-input")]
    assert amounts.count("60") == 1 and amounts.count("40") == 1
    click_button(driver, "Save", within=".modal")
    wait_gone(driver, ".modal")
    assert [r[0] for r in app.query("SELECT rollover_id FROM plugin_budget.rollovers ORDER BY 1")] == ["ro1", "ro2"]


def test_deleting_a_category_asks_first(app):
    driver = app.driver
    click(driver, ".row-name", "Fun")
    press(driver, "d")
    wait_text(driver, ".ask", "Delete this category?")
    screenshot(driver, "plugin-budget-delete")
    press(driver, Keys.ESCAPE)
    wait_gone(driver, ".ask")
    wait_text(driver, ".row-name", "Fun")
    press(driver, "d")
    click(driver, ".ask-yes")
    wait_until("gone", lambda: app.query("SELECT count(*) FROM plugin_budget.categories WHERE category_id = 'f0'")[0][0] == 0)


# Net worth

def test_an_empty_nickname_isnt_a_name(app):
    navigate_to(app.driver, "net-worth")
    wait_text(app.driver, ".nw-view", "Checking")
    screenshot(app.driver, "plugin-net-worth")
