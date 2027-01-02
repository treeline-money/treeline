"""Plan: from somebody's accounts to scenarios, with the same results on the page and in SQL."""

import pytest
from selenium.webdriver.common.by import By
from selenium.webdriver.common.keys import Keys

import plugin_data
from helpers import click, click_button, fill, navigate_to, press, screenshot, wait_for, wait_gone, wait_text, wait_until

SEED = {"plugins": ["plan"]}
BORN = plugin_data.TODAY.year - 40


@pytest.fixture(scope="module", autouse=True)
def money(app):
    """A year of pay and spending, and money that only moves from one account to another"""
    navigate_to(app.driver, "plan")
    wait_for(app.driver, '[data-testid="plan-born"]')
    app.stop()
    monthly = [("chk", 7000, "Pay", "pay", 1), ("chk", -2500, "Rent", "home", 2), ("card", -1500, "Food & fun", "life", 9),
               ("chk", -1500, "Card payment", "card", 20), ("card", 1500, "Payment", "card", 21)]
    months = [plugin_data.month(back) for back in range(12, 0, -1)]
    rows = ", ".join(
        f"('{account}{n}-{first}', '{account}', {amount}, '{what}', '{first.replace(day=day)}', '{first.replace(day=day)}', ['{tag}'])"
        for first in months for n, (account, amount, what, tag, day) in enumerate(monthly)
    )
    path = app.dir / "seed.sql"
    path.write_text(f"""
        INSERT INTO sys_accounts (account_id, name, account_type, classification, currency) VALUES
          ('chk', 'Checking', 'depository', 'asset', 'USD'), ('old', '401(k)', 'investment', 'asset', 'USD'),
          ('fun', 'Brokerage', 'investment', 'asset', 'USD'), ('card', 'Card', 'credit', 'liability', 'USD');
        INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source)
          SELECT uuid(), a, b, '{plugin_data.TODAY}'::TIMESTAMP, 'manual'
          FROM (VALUES ('chk', 30000), ('old', 250000), ('fun', 90000), ('card', -1500)) AS v(a, b);
        INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date, tags)
          VALUES {rows}""", encoding="utf-8")
    app.tl("query", "--allow-writes", "--file", str(path))
    app.start()
    navigate_to(app.driver, "plan")
    wait_for(app.driver, '[data-testid="plan-born"]')


def change(driver, css, value):
    driver.execute_script("""const c = document.querySelector(arguments[0]); c.value = arguments[1];
        c.dispatchEvent(new Event('change', {bubbles: true}))""", css, value)


def shown(driver, what):
    return driver.find_element(By.CSS_SELECTOR, f'[data-testid="plan-{what}"]').text


def percent(part):
    return ">99%" if part >= 0.995 else "<1%" if 0 < part < 0.005 else f"{round(part * 100)}%"


def results(app, scenario):
    """What an AI or `tl query` gets, without the app"""
    [[success, savings, needed, earliest]] = app.query(f"""SELECT success_rate, savings_at_retirement,
        savings_needed_at_retirement, earliest_retirement_age FROM plugin_plan.results WHERE scenario = '{scenario}'""")
    return percent(success), f"${savings:,.0f}", f"${needed:,.0f}", f"Age {earliest}"


def same_as_sql(app, scenario):
    page = lambda: tuple(shown(app.driver, what) for what in ("success", "savings-then", "needed", "earliest"))
    sql = results(app, scenario)
    try:
        wait_until("the page shows it", lambda: page() == sql, timeout=20)
    except AssertionError:
        assert page() == sql
    return sql


def test_starting_a_plan(app):
    driver = app.driver
    fill(driver, '[data-testid="plan-born"]', str(BORN))
    fill(driver, '[data-testid="plan-retire"]', "60")
    wait_text(driver, ".actions", "Choose a type for 2 more accounts")
    assert [e.is_enabled() for e in driver.find_elements(By.CSS_SELECTOR, '[data-testid="plan-start"]')] == [False]
    for account, kind in [("401(k)", "pretax"), ("Brokerage", "taxable")]:
        change(driver, f'[aria-label="Type of {account}"]', kind)
    # It says that paying the card is a transfer. What counts is theirs to choose.
    picked = {row.find_element(By.CSS_SELECTOR, ".label").text: row.find_element(By.TAG_NAME, "input").is_selected()
              for row in driver.find_elements(By.CSS_SELECTOR, ".groups label")}
    assert picked == {"pay": True, "home": True, "life": True, "card": True}
    wait_text(driver, ".groups label", "mostly transfers")
    click(driver, ".groups label", "card")
    screenshot(driver, "plan-setup")
    click(driver, '[data-testid="plan-start"]')
    wait_for(driver, '[data-testid="plan-success"]')
    assert app.query("SELECT name, per_year, starts, ends FROM plugin_plan.amounts ORDER BY position") == [
        ["Current income", 84000, "now", "retirement"], ["Current expenses", -48000, "now", "life"]]
    same_as_sql(app, "Baseline")
    screenshot(driver, "plan")


def test_a_scenario_only_keeps_what_it_changes(app):
    driver = app.driver
    before = same_as_sql(app, "Baseline")
    click(driver, '[data-testid="plan-new"]')
    fill(driver, ".rename", "Retire early")
    press(driver, Keys.ENTER)
    wait_gone(driver, ".rename")
    change(driver, '[data-testid="plan-retirement_age"]', "52")
    wait_until("it's saved", lambda: app.query("SELECT key, value FROM plugin_plan.settings WHERE scenario_id <> 'main'") == [["retirement_age", 52]])
    assert app.query("SELECT count(*) FROM plugin_plan.amounts WHERE scenario_id <> 'main'") == [[0]]
    assert same_as_sql(app, "Retire early") != before
    wait_text(driver, ".compare", "Retire at 52")
    click(driver, "nav .tab", "Baseline")
    assert same_as_sql(app, "Baseline") == before


def test_a_scenario_from_an_ai_is_on_the_page(app):
    """It's written the way the query cookbook says, while the app is open."""
    for sql in ["INSERT INTO plugin_plan.scenarios (scenario_id, name, position) VALUES ('ai', 'New job', 2)",
                """INSERT INTO plugin_plan.amounts (scenario_id, amount_id, name, per_year, starts, ends, from_work)
                   VALUES ('ai', 'new-pay', 'New job', 60000, '45', 'retirement', true)""",
                """INSERT INTO plugin_plan.amounts SELECT * REPLACE ('ai' AS scenario_id, '44' AS ends)
                   FROM plugin_plan.amounts WHERE scenario_id = 'main' AND from_work"""]:
        app.tl("query", "--allow-writes", sql)
    assert app.query("SELECT * FROM plugin_plan.problems") == []
    app.restart()
    navigate_to(app.driver, "plan")
    click(app.driver, "nav .tab", "New job")
    same_as_sql(app, "New job")
    wait_text(app.driver, "aside", "New job")
    screenshot(app.driver, "plan-scenario")


def test_deleting_a_scenario_leaves_the_others(app):
    driver = app.driver
    click(driver, "nav .tab", "Retire early")
    click_button(driver, "Delete", within=".plan .actions")
    click(driver, ".ask-yes")
    wait_until("it's gone", lambda: app.query("SELECT name FROM plugin_plan.scenarios ORDER BY position") == [["Baseline"], ["New job"]])
    assert app.query("SELECT count(*) FROM plugin_plan.settings WHERE key = 'retirement_age'") == [[1]]
    same_as_sql(app, "Baseline")
