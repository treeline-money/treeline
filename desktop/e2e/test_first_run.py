"""First launch: the welcome screen, demo mode, and not being asked twice."""

from selenium.webdriver.common.by import By
from selenium.webdriver.support.ui import WebDriverWait

from helpers import click_button, navigate_to, screenshot, wait_for, wait_gone

SEED = {"first_run": True}


def test_demo_mode_from_the_welcome_screen(app):
    wait_for(app.driver, ".welcome-modal", timeout=60)
    screenshot(app.driver, "first-run-01-welcome")

    click_button(app.driver, "Try Demo Mode", within=".welcome-modal")
    wait_gone(app.driver, ".welcome-modal", timeout=120)

    navigate_to(app.driver, "transactions")
    WebDriverWait(app.driver, 30).until(
        lambda d: len(d.find_elements(By.CSS_SELECTOR, '[role="option"]')) > 5,
        "demo transactions didn't show up",
    )
    screenshot(app.driver, "first-run-02-demo", delay_seconds=0.5)


def test_welcome_screen_shows_only_once(app):
    app.restart()
    wait_for(app.driver, "aside.sidebar", timeout=60)
    # The welcome screen opens over the app once it has loaded.
    navigate_to(app.driver, "transactions")
    assert not app.driver.find_elements(By.CSS_SELECTOR, ".welcome-modal")
