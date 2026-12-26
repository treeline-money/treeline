"""Adding, changing, switching off and deleting auto-tag rules."""

import json
import os

from selenium.webdriver.common.by import By

from helpers import click, click_button, fill, navigate_to, wait_until, wait_text

SEED = {"accounts": [{"file": "checking.csv", "name": "Test Checking", "type": "depository"}]}

MODAL = ".modal-overlay"


def stored(app, step):
    rules = app.query(
        "SELECT name, sql_condition, display_conditions::VARCHAR, to_json(tags)::VARCHAR, enabled, sort_order "
        "FROM sys_transactions_rules ORDER BY sort_order"
    )
    tagged = app.query(
        "SELECT description, amount::DOUBLE, coalesce(to_json(tags)::VARCHAR, '[]'), tags_auto_applied "
        "FROM sys_transactions ORDER BY ALL"
    )
    if path := os.environ.get("SAVE_STATE"):  # to compare two versions
        with open(path, "a") as f:
            f.write(json.dumps([step, rules, tagged], indent=1) + "\n")
    return rules, {name: json.loads(tags) for name, _, tags, _ in tagged}


def add_rule(driver, name, tags, pattern, apply=True, first=False):
    click_button(driver, "Create Rule" if first else "New Rule", within=MODAL)
    fill(driver, "#rule-name", name)
    fill(driver, "#rule-tags", tags)
    fill(driver, "#condition-input", pattern)
    box = driver.find_element(By.CSS_SELECTOR, ".checkbox-group input[type=checkbox]")
    if box.is_selected() != apply:
        box.click()
    click_button(driver, "Create Rule", within=MODAL)
    wait_text(driver, ".rule-name", name)


def test_adding(app):
    driver = app.driver
    navigate_to(driver, "transactions")
    click(driver, ".manage-rules-btn")
    add_rule(driver, "Kid's", "kid's stuff, fun", "Netflix", first=True)
    add_rule(driver, "Pay", "income", "Payroll", apply=False)
    add_rule(driver, "More", "fun, tv", "Netflix")
    rules, tags = stored(app, "add")
    assert [(name, on, order) for name, _, _, _, on, order in rules] == [("Kid's", True, 0), ("Pay", True, 1), ("More", True, 2)]
    assert json.loads(rules[0][3]) == ["kid's stuff", "fun"]
    assert tags["Netflix Subscription"] == ["kid's stuff", "fun", "tv"]
    assert tags["Payroll Deposit"] == [] and tags["Spotify"] == []


def test_changing(app):
    driver = app.driver
    card = wait_text(driver, ".rule-card", "Pay")
    card.find_element(By.CSS_SELECTOR, ".toggle-track").click()
    wait_until("switched off", lambda: stored(app, "off")[0][1][4] is False)
    click(driver, ".rule-name", "Pay")
    fill(driver, "#rule-tags", "salary, it's")
    click_button(driver, "Save", within=MODAL)
    wait_text(driver, ".rule-tag", "salary")
    rules, _ = stored(app, "change")
    assert json.loads(rules[1][3]) == ["salary", "it's"] and rules[1][4] is False and rules[1][5] == 1


def test_deleting(app):
    driver = app.driver
    before = len(driver.find_elements(By.CSS_SELECTOR, ".rule-card"))
    card = wait_text(driver, ".rule-card", "More")
    card.find_element(By.XPATH, ".//button[contains(., 'Delete')]").click()
    wait_until("deleted", lambda: len(driver.find_elements(By.CSS_SELECTOR, ".rule-card")) == before - 1)
    rules, tags = stored(app, "delete")
    assert [r[0] for r in rules] == ["Kid's", "Pay"]
    assert tags["Netflix Subscription"] == ["kid's stuff", "fun", "tv"], "tags stay"
