"""What the plugins count, and what they don't: money that only moves, comes today, or is there once."""

import datetime as dt
import json

import pytest
from selenium.webdriver.common.by import By

import plugin_data
from helpers import click, navigate_to, screenshot, wait_for, wait_text, wait_until

PLUGINS = ["budget", "goals", "subscriptions", "cashflow", "emergency-fund", "net-worth"]
SEED = {"plugins": PLUGINS}
TODAY = plugin_data.TODAY
THIS, LAST = (plugin_data.month(back).strftime("%Y-%m") for back in (0, 1))
FIRST_BALANCE = TODAY - dt.timedelta(days=100)


def seed():
    rows = []
    add = lambda account, day, amount, what, *tags: rows.append((account, amount, what, day, list(tags)))
    for back in range(1, 7):
        month = plugin_data.month(back)
        add("chk", month.replace(day=2), -1000, "Rent", "rent", "home")
        add("card", month.replace(day=5), -300, "Food", "food")
        add("card", month.replace(day=6), -15.49, "NETFLIX.COM")
        # Paying the card, and putting something aside
        add("chk", month.replace(day=20), -315.49, "Card payment", "card")
        add("card", month.replace(day=21), 315.49, "Payment, thank you", "card")
        add("chk", month.replace(day=16), -200, "To savings", "aside")
        add("sav", month.replace(day=17), 200, "From checking", "aside")
    add("chk", plugin_data.month(3).replace(day=12), -120, "Once a year", "yearly")
    add("chk", TODAY, 2000, "Pay", "pay")
    values = ", ".join(
        f"('t{n}', '{account}', {amount}, '{what}', '{day}', '{day}', {tags if tags else 'NULL'})"
        for n, (account, amount, what, day, tags) in enumerate(rows)
    )
    both = json.dumps([{"account_id": "sav", "allocation_type": "percentage", "allocation_value": 100}])
    return f"""
        INSERT INTO sys_accounts (account_id, name, account_type, classification, currency) VALUES
          ('old', 'Another checking', 'checking', 'asset', 'USD'), ('chk', 'Checking', 'checking', 'asset', 'USD'),
          ('sav', 'Savings', 'savings', 'asset', 'USD'), ('card', 'Card', 'credit', 'liability', 'USD');
        INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source)
          SELECT uuid(), a, b, d, 'sync' FROM (VALUES ('chk', 5000), ('sav', 6000), ('card', -100), ('old', 10)) AS v(a, b),
            (VALUES ('{FIRST_BALANCE} 12:00:00'::TIMESTAMP), ('{TODAY} 23:00:00'::TIMESTAMP)) AS w(d);
        INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date, tags)
          VALUES {values};
        INSERT INTO plugin_budget.categories (category_id, month, type, name, expected, tags, sort_order) VALUES
          ('y', '{THIS}', 'expense', 'Yearly', 10, ['yearly'], 0), ('r', '{LAST}', 'expense', 'Rent', 1000, ['rent'], 0);
        INSERT INTO plugin_cashflow.scheduled (id, description, amount, date) VALUES
          ('pay', 'Pay', 2000, '{TODAY}'), ('not-yet', 'Dentist', -40, '{TODAY}'),
          ('later', 'Pay', 2000, '{TODAY + dt.timedelta(days=14)}');
        INSERT INTO plugin_goals.goals (id, name, target_amount, allocations, starting_balance) VALUES
          ('trip', 'Trip', 8000, '{both}', 0), ('car', 'Car', 9000, '{both}', 0)"""


@pytest.fixture(scope="module", autouse=True)
def data(app):
    for view, css in {"budget": ".budget-view", "goals": ".empty", "subscriptions": ".subscriptions-view",
                      "cashflow-view": ".cashflow-view", "emergency-fund": ".calc-panel"}.items():
        navigate_to(app.driver, view)
        wait_for(app.driver, css)
    app.stop()
    path = app.dir / "seed.sql"
    path.write_text(seed(), encoding="utf-8")
    app.tl("query", "--allow-writes", "--file", str(path))
    app.start()


def text(driver, css):
    return driver.find_element(By.CSS_SELECTOR, css).text


def test_money_that_only_moves_isnt_an_expense(app):
    driver = app.driver
    navigate_to(driver, "emergency-fund")
    total = ".calc-panel:nth-child(2) .panel-total"
    wait_text(driver, total, "/mo")
    real, moved = 1000 + 300 + 15.49 + 120 / 6, 315.49 + 200
    assert text(driver, total) == f"${real:,.2f}/mo"
    # It's in the list, and can be counted again.
    row = wait_text(driver, ".expense-row", "Transfers between your accounts")
    driver.execute_script("arguments[0].scrollIntoView()", row)
    assert f"${moved:,.2f}" in row.text and "%" not in row.text
    click(driver, ".expense-row-main", "Transfers between your accounts")
    wait_until("both", lambda: text(driver, total) == f"${real + moved:,.2f}/mo")
    click(driver, ".expense-row-main", "Transfers between your accounts")
    wait_until("the expenses again", lambda: text(driver, total) == f"${real:,.2f}/mo")


def test_percentages_are_of_all_expenses(app):
    """Rent has two tags. It's still paid only once."""
    share = 1000 / (1000 + 300 + 15.49 + 120 / 6)
    for tag in ("rent", "home"):
        assert f"{share:.1%}" in wait_text(app.driver, ".expense-row", tag).text


def test_without_accounts_theres_no_result(app):
    hero = text(app.driver, ".calc-hero")
    assert "Choose the accounts your emergency fund is in" in hero and "0.0" not in hero
    screenshot(app.driver, "plugin-emergency-fund-start")
    click(app.driver, ".fund-account-main", "Savings")
    wait_text(app.driver, ".runway-number", f"{6000 / (1000 + 300 + 15.49 + 120 / 6):.1f}")


def test_paying_the_card_isnt_a_subscription(app):
    navigate_to(app.driver, "subscriptions")
    wait_text(app.driver, ".subscriptions-view tbody", "NETFLIX")
    shown = text(app.driver, ".subscriptions-view tbody")
    assert "Rent" in shown and "Food" in shown  # The same every month
    assert "Card payment" not in shown and "To savings" not in shown
    wait_text(app.driver, ".subscriptions-view", "3 active")


def test_what_arrived_today_counts_once(app):
    """Today's balance has the pay already, and not the dentist. It's the account that most is paid from."""
    driver = app.driver
    navigate_to(driver, "cashflow-view")
    wait_text(driver, ".table-row", "Dentist")
    assert [e.text for e in driver.find_elements(By.CSS_SELECTOR, ".account-chip.selected")] == ["Checking"]
    rows = [e.text.replace("\n", " ") for e in driver.find_elements(By.CSS_SELECTOR, ".table-row")]
    assert len(rows) == 2, rows
    assert "Dentist" in rows[0] and "$4,960" in rows[0]
    assert "Pay" in rows[1] and "$6,960" in rows[1]


def test_money_in_two_goals_is_pointed_out(app):
    navigate_to(app.driver, "goals")
    note = wait_for(app.driver, ".counted-twice").text
    assert "Trip" in note and "Car" in note
    assert "together count $12,000.00 from Savings, which only has $6,000.00" in note


def test_months_without_spending_count_in_the_average(app):
    """120 in one of the five months that are over. This one isn't."""
    navigate_to(app.driver, "budget")
    click(app.driver, ".budget-view .row-name", "Yearly")
    wait_text(app.driver, ".trend-avg", "$24.00")
    assert len(app.driver.find_elements(By.CSS_SELECTOR, ".trend-row")) == 6


def test_a_bill_paid_as_planned_isnt_a_warning(app):
    driver = app.driver
    click(driver, ".budget-view .nav-btn")
    click(driver, ".budget-view .row-name", "Rent")
    row = next(r for r in driver.find_elements(By.CSS_SELECTOR, ".budget-table tr") if r.text.startswith("Rent"))
    assert "accent-success" in row.find_elements(By.TAG_NAME, "td")[2].get_attribute("style")


def test_a_year_that_isnt_one_says_since_when(app):
    navigate_to(app.driver, "net-worth")
    label = wait_for(app.driver, ".nw-delta-label")
    assert label.text.lower() == f"since {FIRST_BALANCE:%b} {FIRST_BALANCE.day}, {FIRST_BALANCE.year}".lower()
    click(app.driver, ".nw-range-pill", "1M")
    wait_until("a month", lambda: app.driver.find_element(By.CSS_SELECTOR, ".nw-delta-label").text == "1M")
