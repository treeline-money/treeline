"""Savings goals: what's saved, and what's asked before something is gone."""

import datetime as dt
import json

import pytest
from selenium.webdriver.common.by import By
from selenium.webdriver.common.keys import Keys

import plugin_data
from helpers import click, click_button, fill, navigate_to, press, screenshot, wait_for, wait_gone, wait_text, wait_until

SEED = {"plugins": ["goals"]}
TODAY = plugin_data.TODAY


def allocations(*accounts):
    rows = [{"account_id": a, "allocation_type": "percentage", "allocation_value": 100} for a in accounts]
    return "'" + json.dumps(rows) + "'"


@pytest.fixture(scope="module", autouse=True)
def goals(app):
    """The plugin makes its table. Then the bank repeats itself, as it does when nothing has changed."""
    navigate_to(app.driver, "goals")
    wait_for(app.driver, ".goals-grid, .empty")
    app.stop()
    path = app.dir / "seed.sql"
    path.write_text(f"""
        INSERT INTO sys_accounts (account_id, name, nickname, account_type, classification, currency) VALUES
          ('chk', 'Checking', '', 'checking', 'asset', 'USD'), ('sav', 'Savings', NULL, 'savings', 'asset', 'USD'),
          ('new', 'New', NULL, 'savings', 'asset', 'USD');
        INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source)
          SELECT uuid(), a, b, '{TODAY}'::TIMESTAMP - INTERVAL 1 DAY, 'sync'
          FROM (VALUES ('chk', 1500), ('sav', 6000)) AS v(a, b), range(9)
          UNION ALL SELECT uuid(), 'sav', b, '{TODAY}'::TIMESTAMP - INTERVAL 40 DAY + INTERVAL (h) HOUR, 'sync'
          FROM (VALUES (20, 2000), (3, 100), (9, 400)) AS v(h, b);
        INSERT INTO plugin_goals.goals (id, name, target_amount, target_date, allocations, starting_balance) VALUES
          ('trip', 'Trip', 8000, '{TODAY}'::DATE + 1, {allocations('sav')}, 0),
          ('car', 'Car', 1000, '{TODAY}', {allocations('chk')}, 0),
          ('jar', 'Cookie jar', 400, NULL, NULL, 100),
          ('none', 'Nothing yet', 500, NULL, {allocations('new')}, 50)""", encoding="utf-8")
    app.tl("query", "--allow-writes", "--file", str(path))
    app.start()
    navigate_to(app.driver, "goals")
    wait_text(app.driver, ".goal-card", "Trip")


def card(driver, name):
    return next(c for c in driver.find_elements(By.CSS_SELECTOR, ".goal-card") if name in c.text)


def test_each_account_is_offered_once(app):
    click(app.driver, ".header button", "+ New Goal")
    click_button(app.driver, "+ Add Account", within=".modal")
    options = [o.text for o in app.driver.find_elements(By.CSS_SELECTOR, ".allocation-account option")]
    screenshot(app.driver, "goals-accounts")
    assert options == ["Checking ($1,500.00)", "New ($0.00)", "Savings ($6,000.00)"]
    click_button(app.driver, "Cancel", within=".modal")


def test_a_goal_without_accounts_shows_what_has_been_saved(app):
    assert "$100.00" in card(app.driver, "Cookie jar").text and "25%" in card(app.driver, "Cookie jar").text


def test_an_empty_account_counts_as_nothing(app):
    text = card(app.driver, "Nothing yet").text
    assert "$0.00" in text and "$50.00" not in text


def test_the_last_day_isnt_late(app):
    assert "Due today" in card(app.driver, "Car").text
    assert "1 day left" in card(app.driver, "Trip").text
    monthly = card(app.driver, "Trip").text.upper().split("MONTHLY NEEDED")[1].split()[0]
    assert monthly == "$2,000.00", "Not more than what's missing"


def test_a_day_ends_with_its_last_balance(app):
    """The chart starts at the balance from 20:00, not at one from that morning."""
    card(app.driver, "Trip").click()
    wait_text(app.driver, ".detail-modal", "Progress Over Time")
    screenshot(app.driver, "goals-details")
    points = app.driver.find_elements(By.CSS_SELECTOR, ".chart-svg circle")
    # 8,000 is at the top (10) and nothing at the bottom (130).
    assert abs(float(points[0].get_attribute("cy")) - (130 - 120 * 2000 / 8000)) < 1
    press(app.driver, Keys.ESCAPE)
    wait_gone(app.driver, ".detail-modal")


def test_cancel_changes_nothing(app):
    driver = app.driver
    card(driver, "Trip").find_element(By.CSS_SELECTOR, "[title=Edit]").click()
    fill(driver, ".modal .allocation-value", "10")
    click_button(driver, "Cancel", within=".modal")
    wait_gone(driver, ".modal")
    assert "(100%)" in card(driver, "Trip").text


def test_a_new_goal_has_its_chart_right_away(app):
    driver = app.driver
    click(driver, ".header button", "+ New Goal")
    click_button(driver, "Create Goal", within=".modal")
    wait_text(driver, ".toast", "A goal needs a name")
    fill(driver, ".modal input[placeholder^='e.g.']", "Boat")
    fill(driver, ".modal input[placeholder='10000']", "9000")
    for _ in range(2):
        click_button(driver, "+ Add Account", within=".modal")
    taken = [o.text for o in driver.find_elements(By.CSS_SELECTOR, ".allocation-account option")
             if o.get_attribute("disabled")]
    assert taken == ["New ($0.00)", "Checking ($1,500.00)"], "Each account can only be chosen once"
    screenshot(driver, "goals-new")
    click_button(driver, "Create Goal", within=".modal")
    wait_text(driver, ".goal-card", "Boat")
    card(driver, "Boat").click()
    wait_text(driver, ".detail-modal", "Boat")
    dates = [f"{day:%b} {day.day}" for day in (TODAY - dt.timedelta(days=1), TODAY)]
    shown = lambda: [t.text for t in driver.find_elements(By.CSS_SELECTOR, ".chart-svg text")][-2:]
    wait_until("the chart has both days", lambda: shown() == dates, timeout=10)
    driver.find_element(By.CSS_SELECTOR, ".detail-modal .close").click()


def test_completing_a_goal_doesnt_open_it(app):
    driver = app.driver
    click_button(driver, "Mark Complete", within=".goals-grid")
    wait_text(driver, ".completed-toggle", "Completed Goals (1)")
    assert not driver.find_elements(By.CSS_SELECTOR, ".detail-modal")


def test_deleting_asks_first(app):
    driver = app.driver
    count = lambda: app.query("SELECT count(*) FROM plugin_goals.goals WHERE id = 'jar'")[0][0]
    card(driver, "Cookie jar").find_element(By.CSS_SELECTOR, "[title=Delete]").click()
    wait_text(driver, ".ask", "Delete this goal?")
    screenshot(driver, "goals-delete")
    assert driver.switch_to.active_element.text == "Cancel", "That's what Enter does"
    press(driver, Keys.ESCAPE)
    wait_gone(driver, ".ask")
    assert count() == 1
    card(driver, "Cookie jar").find_element(By.CSS_SELECTOR, "[title=Delete]").click()
    click(driver, ".ask-yes")
    wait_until("no jar", lambda: count() == 0)


def test_a_picture_from_a_file(app):
    driver = app.driver
    card(driver, "Trip").find_element(By.CSS_SELECTOR, "[title=Edit]").click()
    wait_for(driver, ".modal .choose")
    # The window to choose a file belongs to the system, so the file comes from the page.
    driver.execute_script("""
        const canvas = Object.assign(document.createElement("canvas"), {width: 2000, height: 1000});
        canvas.getContext("2d").fillRect(0, 0, 2000, 1000);
        canvas.toBlob((blob) => {
            const files = new DataTransfer();
            files.items.add(new File([blob], "boat.png", {type: "image/png"}));
            const input = document.querySelector(".modal input[type=file]");
            input.files = files.files;
            input.dispatchEvent(new Event("change", {bubbles: true}));
        });""")
    wait_for(driver, ".modal .picture img")
    screenshot(driver, "goals-picture")
    click_button(driver, "Save Changes", within=".modal")
    picture = wait_for(driver, ".goal-image img")
    assert driver.execute_script("return arguments[0].naturalWidth", picture) == 800
    app.restart()
    navigate_to(app.driver, "goals")
    wait_for(app.driver, ".goal-image img")


def test_a_picture_that_isnt_there_anymore_is_left_out(app):
    app.stop()
    app.tl("query", "--allow-writes", "UPDATE plugin_goals.goals SET image_url = '/Users/me/boat.jpg' WHERE id = 'trip'")
    app.start()
    navigate_to(app.driver, "goals")
    wait_text(app.driver, ".goal-card", "Trip")
    wait_gone(app.driver, ".goal-image")
