"""Numbers and labels that have to be true whatever somebody chooses to count."""

import datetime as dt
import json

import pytest
from selenium.webdriver.common.by import By

import plugin_data
from helpers import click, navigate_to, screenshot, wait_for, wait_text, wait_until

PLUGINS = ["budget", "goals", "cashflow", "emergency-fund", "net-worth"]
SEED = {"plugins": PLUGINS}
TODAY = plugin_data.TODAY
THIS, LAST = (plugin_data.month(back).strftime("%Y-%m") for back in (0, 1))
FIRST_BALANCE = TODAY - dt.timedelta(days=100)
ALL = 1000 + 300 + 15.49 + 120 / 6 + 315.49 + 200  # What leaves their accounts in a month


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
    linked = lambda account: json.dumps([{"account_id": account, "allocation_type": "percentage", "allocation_value": 100}])
    return f"""
        INSERT INTO sys_accounts (account_id, name, account_type, classification, currency) VALUES
          ('old', 'Another checking', 'checking', 'asset', 'USD'), ('chk', 'Checking', 'checking', 'asset', 'USD'),
          ('sav', 'Savings', 'savings', 'asset', 'USD'), ('card', 'Card', 'credit', 'liability', 'USD');
        INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source)
          SELECT uuid(), a, b, d, 'sync' FROM (VALUES ('chk', 5000), ('sav', 6000), ('card', -100), ('old', 10)) AS v(a, b),
            (VALUES ('{FIRST_BALANCE} 12:00:00'::TIMESTAMP), ('{TODAY} 23:00:00'::TIMESTAMP)) AS w(d);
        UPDATE sys_balance_snapshots SET balance = 500 WHERE account_id = 'old' AND snapshot_time::DATE = '{TODAY}';
        INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date, tags)
          VALUES {values};
        INSERT INTO plugin_budget.categories (category_id, month, type, name, expected, tags, sort_order) VALUES
          ('y', '{THIS}', 'expense', 'Yearly', 10, ['yearly'], 0), ('r', '{LAST}', 'expense', 'Rent', 1000, ['rent'], 0),
          ('i', '{THIS}', 'income', 'Income', 3000, ['pay'], 1);
        INSERT INTO plugin_budget.rollovers (rollover_id, source_month, from_category, to_category, to_month, amount)
          VALUES ('ro', '{LAST}', 'Rent', 'Yearly', '{THIS}', 25);
        INSERT INTO plugin_cashflow.scheduled (id, description, amount, date) VALUES
          ('pay', 'Pay', 2000, '{TODAY}'), ('not-yet', 'Dentist', -40, '{TODAY}'),
          ('later', 'Pay', 2000, '{TODAY + dt.timedelta(days=14)}');
        INSERT INTO plugin_goals.goals (id, name, target_amount, target_date, allocations, starting_balance, created_at) VALUES
          ('same', 'Boat', 9000, '{TODAY + dt.timedelta(days=60)}', '{linked("sav")}', 0, '{TODAY - dt.timedelta(days=50)}'),
          ('more', 'Trip', 900, '{TODAY + dt.timedelta(days=60)}', '{linked("old")}', 0, '{TODAY - dt.timedelta(days=50)}')"""


@pytest.fixture(scope="module", autouse=True)
def data(app):
    for view, css in {"budget": ".budget-view", "goals": ".empty",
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


def test_people_choose_by_tag_what_counts(app):
    """Everything does until they say otherwise, also paying the card and putting money aside."""
    driver = app.driver
    navigate_to(driver, "emergency-fund")
    total = ".calc-panel:nth-child(2) .panel-total"
    wait_text(driver, total, "/mo")
    assert text(driver, total) == f"${ALL:,.2f}/mo"
    for tag, left in (("card", ALL - 315.49), ("aside", ALL - 315.49 - 200)):
        click(driver, ".expense-row-main", tag)
        wait_until(f"without {tag}", lambda: text(driver, total) == f"${left:,.2f}/mo")
    for tag in ("card", "aside"):
        click(driver, ".expense-row-main", tag)
    wait_until("all again", lambda: text(driver, total) == f"${ALL:,.2f}/mo")


def test_percentages_are_of_all_expenses(app):
    """Rent has two tags. It's still paid only once."""
    share = 1000 / ALL
    for tag in ("rent", "home"):
        assert f" {round(share * 100, 1):g}%" in wait_text(app.driver, ".expense-row", tag).text


def test_without_accounts_theres_no_result(app):
    hero = text(app.driver, ".calc-hero")
    assert "Choose the accounts your emergency fund is in" in hero and "0.0" not in hero
    screenshot(app.driver, "plugin-emergency-fund-start")
    click(app.driver, ".fund-account-main", "Savings")
    wait_text(app.driver, ".runway-number", f"{6000 / ALL:.1f}")


def test_it_starts_with_the_account_that_most_is_paid_from(app):
    navigate_to(app.driver, "cashflow-view")
    wait_text(app.driver, ".table-row", "Dentist")
    assert [e.text for e in app.driver.find_elements(By.CSS_SELECTOR, ".account-chip.selected")] == ["Checking"]


def test_savings_that_dont_grow_have_no_date(app):
    """6,000 for months isn't 6,000 since there's a goal. The other account went from 10 to 500."""
    navigate_to(app.driver, "goals")
    boat, trip = (wait_text(app.driver, ".goal-card", name).text.upper() for name in ("Boat", "Trip"))
    pace = lambda card: card.split("AT CURRENT PACE")[1].split()[0]
    assert pace(boat) == "–"
    assert pace(trip) in "JAN FEB MAR APR MAY JUN JUL AUG SEP OCT NOV DEC".split()


def test_the_balance_is_whats_left(app):
    """2,000 came in, nothing went out, and 25 are from last month. 3,000 and 10 were planned."""
    navigate_to(app.driver, "budget")
    balance = wait_text(app.driver, ".metric-card", "income + expenses")
    wait_until("the balance", lambda: "$2,025.00" in balance.text)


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


def test_without_income_the_balance_is_whats_left_of_the_plan(app):
    """Last month only has rent: 1,000 planned and 1,000 paid."""
    wait_text(app.driver, ".current-month", plugin_data.month(1).strftime("%b"))
    balance = lambda: wait_text(app.driver, ".metric-card", "income + expenses").text
    wait_until(f"the balance, not {balance()!r}", lambda: "$0.00" in balance(), timeout=20)


def test_a_year_that_isnt_one_says_since_when(app):
    navigate_to(app.driver, "net-worth")
    label = wait_for(app.driver, ".nw-delta-label")
    assert label.text.lower() == f"since {FIRST_BALANCE:%b} {FIRST_BALANCE.day}, {FIRST_BALANCE.year}".lower()
    click(app.driver, ".nw-range-pill", "1M")
    wait_until("a month", lambda: app.driver.find_element(By.CSS_SELECTOR, ".nw-delta-label").text == "1M")
