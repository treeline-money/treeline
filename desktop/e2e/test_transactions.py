"""Adding, changing, splitting and deleting transactions, and what's stored."""

import json
import os

from selenium.webdriver.common.by import By
from selenium.webdriver.common.keys import Keys

from helpers import click, click_button, fill, navigate_to, press, wait_for, wait_gone, wait_text

SEED = {"accounts": [{"file": "checking.csv", "name": "Test Checking", "type": "depository"}]}

MODAL = ".modal-overlay"
STATE = """
SELECT t.description, t.amount::DOUBLE, t.transaction_date::VARCHAR, t.posted_date::VARCHAR, t.notes,
       coalesce(to_json(t.tags)::VARCHAR, '[]'), t.tags_auto_applied, t.is_manual, t.deleted_at IS NOT NULL,
       p.description, t.external_ids::VARCHAR, t.csv_fingerprint IS NOT NULL, t.csv_batch_id IS NOT NULL
FROM sys_transactions t LEFT JOIN sys_transactions p ON t.parent_transaction_id = p.transaction_id
ORDER BY ALL"""


def state(app, step):
    rows = app.query(STATE)
    if path := os.environ.get("SAVE_STATE"):  # to compare two versions
        with open(path, "a") as f:
            f.write(json.dumps([step, rows], indent=1) + "\n")
    return {
        (description, amount): {"tags": json.loads(tags), "notes": notes, "day": day, "deleted": deleted, "part_of": whole}
        for description, amount, day, _, notes, tags, _, _, deleted, whole, *_ in rows
    }


def menu(driver, row, item):
    row = wait_text(driver, '[role="option"]', row)
    row.find_element(By.CSS_SELECTOR, ".row-menu-btn").click()
    click(driver, ".menu-item", item)


def total(app):
    return round(app.query("SELECT sum(amount)::DOUBLE FROM transactions")[0][0], 2)


def test_editing(app):
    driver = app.driver
    navigate_to(driver, "transactions")
    menu(driver, "Electric Bill", "Edit")
    fill(driver, "#modal-desc", "Power, it's \"green\"")
    fill(driver, "#modal-amount", "-45.10")
    fill(driver, "#modal-tags", "kid's stuff, home")
    fill(driver, "#modal-notes", "a\nb")
    click_button(driver, "Save", within=MODAL)
    wait_gone(driver, "#modal-desc")
    wait_text(driver, ".row-tags .tag", "kid's stuff")
    edited = state(app, "edit")[("Power, it's \"green\"", -45.10)]
    assert edited["tags"] == ["kid's stuff", "home"] and edited["notes"] == "a\nb"
    assert edited["day"] == "2026-04-04"


def test_tagging_several_at_once(app):
    driver = app.driver
    for name in ["Netflix", "Spotify"]:
        row = wait_text(driver, '[role="option"]', name)
        row.find_element(By.CSS_SELECTOR, ".row-checkbox").click()
    wait_text(driver, '[role="option"]', "Spotify").find_element(By.CSS_SELECTOR, ".add-tag-placeholder").click()
    fill(driver, ".inline-row-editor input", "fun, x")
    press(driver, Keys.ENTER)
    wait_text(driver, ".row-tags .tag", "fun")
    after = state(app, "tag")
    tagged = {name for (name, _), t in after.items() if "fun" in t["tags"]}
    assert "Spotify" in tagged
    for name in ["Netflix", "Spotify"]:
        row = wait_text(driver, '[role="option"]', name)
        if "☑" in row.find_element(By.CSS_SELECTOR, ".row-checkbox").text:
            row.find_element(By.CSS_SELECTOR, ".row-checkbox").click()


def test_adding(app):
    driver = app.driver
    before = total(app)
    click(driver, ".overflow-menu-btn, .overflow-btn, [title='More actions']")
    click(driver, ".overflow-menu-item", "Add")
    fill(driver, "#add-desc", "Lunch")
    driver.execute_script(
        """const date = document.querySelector('#add-date'), account = document.querySelector('#add-account');
        date.value = '2026-04-20'; date.dispatchEvent(new Event('input', {bubbles: true}));
        account.selectedIndex = 1; account.dispatchEvent(new Event('change', {bubbles: true}));"""
    )
    fill(driver, "#add-amount", "12.34")
    fill(driver, "#add-tags", "food, o'clock")
    click_button(driver, "Add Transaction", within=".modal-actions")
    wait_text(driver, '[role="option"]', "Lunch")
    added = state(app, "add")[("Lunch", -12.34)]
    assert added["tags"] == ["food", "o'clock"] and added["day"] == "2026-04-20"
    assert total(app) == round(before - 12.34, 2)


def test_splitting_and_unsplitting(app):
    driver = app.driver
    before = total(app)
    menu(driver, "Lunch", "Split")
    amounts = [".split-row:nth-child(1) .split-amount", ".split-row:nth-child(2) .split-amount"]
    fill(driver, amounts[0], "-10")
    split = driver.find_element(By.CSS_SELECTOR, ".modal-actions .btn.primary")
    assert not split.is_enabled(), "the parts have to add up"
    fill(driver, amounts[1], "-2.34")
    fill(driver, ".split-row:nth-child(2) .split-desc", "Tip")
    click_button(driver, "Split", within=".modal-actions")
    wait_text(driver, '[role="option"]', "Tip")
    after = state(app, "split")
    assert after[("Lunch", -12.34)]["deleted"]
    for part in [("Lunch", -10.0), ("Tip", -2.34)]:
        assert after[part]["part_of"] == "Lunch" and not after[part]["deleted"]
        assert after[part]["tags"] == ["food", "o'clock"] and after[part]["day"] == "2026-04-20"
    assert total(app) == before

    menu(driver, "Tip", "Unsplit")
    click_button(driver, "Unsplit", within=MODAL)
    wait_gone(driver, MODAL)
    after = state(app, "unsplit")
    assert not after[("Lunch", -12.34)]["deleted"]
    assert after[("Lunch", -10.0)]["deleted"] and after[("Tip", -2.34)]["deleted"]
    assert total(app) == before


def test_deleting(app):
    driver = app.driver
    menu(driver, "Lunch", "Delete")
    click_button(driver, "Delete", within=MODAL)
    wait_gone(driver, MODAL)
    assert state(app, "delete")[("Lunch", -12.34)]["deleted"]
    assert not driver.find_elements(By.XPATH, "//*[@role='option'][contains(., 'Lunch')]")


def test_deleting_several_at_once(app):
    driver = app.driver
    before = total(app)
    for name in ["Target", "Costco"]:
        row = wait_text(driver, '[role="option"]', name)
        row.find_element(By.CSS_SELECTOR, ".row-checkbox").click()
    click(driver, ".btn.danger.small")
    click_button(driver, "Delete 2", within=MODAL)
    wait_gone(driver, MODAL)
    after = state(app, "delete several")
    assert after[("Target", -67.80)]["deleted"] and after[("Costco", -128.45)]["deleted"]
    assert total(app) == round(before + 67.80 + 128.45, 2)


def test_typing_an_amount_with_a_comma(app):
    driver = app.driver
    click(driver, ".overflow-menu-btn, .overflow-btn, [title='More actions']")
    click(driver, ".overflow-menu-item", "Add")
    fill(driver, "#add-desc", "Rent")
    driver.execute_script(
        """const account = document.querySelector('#add-account');
        account.selectedIndex = 1; account.dispatchEvent(new Event('change', {bubbles: true}));"""
    )
    # Not 12, and not 1250
    fill(driver, "#add-amount", "12,50")
    click_button(driver, "Add Transaction", within=".modal-actions")
    wait_text(driver, ".form-error", "Invalid amount")
    fill(driver, "#add-amount", "$1,234.56")
    click_button(driver, "Add Transaction", within=".modal-actions")
    wait_text(driver, '[role="option"]', "Rent")
    assert ("Rent", -1234.56) in state(app, "add with comma")

    menu(driver, "Rent", "Edit")
    fill(driver, "#modal-amount", "-2,000")
    click_button(driver, "Save", within=MODAL)
    wait_gone(driver, "#modal-desc")
    assert ("Rent", -2000.0) in state(app, "edit with comma")

    menu(driver, "Rent", "Split")
    fill(driver, ".split-row:nth-child(1) .split-amount", "-1,500.50")
    fill(driver, ".split-row:nth-child(2) .split-amount", "-499.50")
    fill(driver, ".split-row:nth-child(2) .split-desc", "Parking")
    click_button(driver, "Split", within=".modal-actions")
    wait_text(driver, '[role="option"]', "Parking")
    after = state(app, "split with comma")
    assert after[("Rent", -1500.5)]["part_of"] == "Rent" and ("Parking", -499.5) in after
