"""First launch: the welcome screen, looking around in the demo, and leaving it."""

import time

from selenium.webdriver.common.by import By
from selenium.webdriver.support.ui import WebDriverWait

from helpers import (
    click_button,
    navigate_to,
    page_restarts,
    screenshot,
    wait_for,
    wait_gone,
    wait_text,
)

# The demo opens with these two, and downloads them if they aren't there.
SEED = {"first_run": True, "plugins": ["net-worth", "budget"]}

COUNT = "SELECT (SELECT count(*) FROM sys_transactions), (SELECT count(*) FROM sys_balance_snapshots)"


def test_the_demo_opens_with_something_to_see(app):
    wait_for(app.driver, ".welcome-modal", timeout=60)
    screenshot(app.driver, "first-run-01-welcome")

    with page_restarts(app.driver):
        click_button(app.driver, "Try Demo Mode", within=".welcome-modal")
    wait_for(app.driver, '[data-testid="tab-net-worth"]', timeout=60)
    wait_text(app.driver, "body", "Retirement")
    screenshot(app.driver, "first-run-02-demo", delay_seconds=0.5)

    navigate_to(app.driver, "transactions")
    WebDriverWait(app.driver, 30).until(
        lambda d: len(d.find_elements(By.CSS_SELECTOR, '[role="option"]')) > 5,
        "demo transactions didn't show up",
    )


def test_the_demo_is_the_same_the_next_time(app):
    before = app.query(COUNT)
    app.restart()
    navigate_to(app.driver, "transactions")
    time.sleep(5)  # A sync starts, or a welcome screen would open, a moment after it loads.
    assert not app.driver.find_elements(By.CSS_SELECTOR, ".welcome-modal")
    assert app.query(COUNT) == before


def test_leaving_the_demo_asks_how_to_start(app):
    with page_restarts(app.driver):
        click_button(app.driver, "Exit Demo Mode")
    wait_for(app.driver, ".welcome-modal", timeout=60)

    # Changing your mind leads to a page with the same choices.
    click_button(app.driver, "Import Data", within=".welcome-modal")
    click_button(app.driver, "Cancel", within=".modal-overlay")
    wait_gone(app.driver, ".modal-overlay")
    wait_text(app.driver, "body", "No accounts yet")


def test_the_welcome_screen_goes_once_there_is_an_account(app):
    app.restart()
    wait_for(app.driver, ".welcome-modal", timeout=60)
    app.stop()
    app.tl(
        "query",
        "--allow-writes",
        "INSERT INTO sys_accounts (account_id, name, currency, is_manual, created_at, updated_at)"
        " VALUES (uuid(), 'Checking', 'USD', true, TIMESTAMP '2026-04-01', TIMESTAMP '2026-04-01')",
    )
    app.start()
    navigate_to(app.driver, "accounts")
    time.sleep(3)
    assert not app.driver.find_elements(By.CSS_SELECTOR, ".welcome-modal")
