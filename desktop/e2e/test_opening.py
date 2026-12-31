"""What the app opens with, and switching plugins on and off while it runs."""

import json

from selenium.webdriver.common.by import By
from selenium.webdriver.support.ui import WebDriverWait

from helpers import (
    close_settings,
    navigate_to,
    open_settings,
    wait_for,
    wait_gone,
    wait_text,
    wait_until,
)

SEED = {"accounts": [{"file": "checking.csv", "name": "Checking"}], "plugins": ["budget", "goals"]}


def tabs(driver):
    found = driver.find_elements(By.CSS_SELECTOR, '[data-testid^="tab-"]')
    return [tab.get_attribute("data-testid").removeprefix("tab-") for tab in found]


def remembered(app):
    settings = json.loads((app.dir / "settings.json").read_text())
    return settings["app"].get("openTabs", {})


def test_the_first_time_it_opens_with_the_accounts(app):
    wait_for(app.driver, '[data-testid="tab-accounts"]', timeout=60)
    wait_text(app.driver, ".detail-name", "Checking")
    assert tabs(app.driver) == ["accounts"]


def test_it_opens_where_you_left_off(app):
    navigate_to(app.driver, "goals")
    navigate_to(app.driver, "budget")
    navigate_to(app.driver, "transactions")
    navigate_to(app.driver, "goals")
    wait_until("the tabs are saved", lambda: remembered(app).get("active") == "goals")

    app.restart()
    wait_text(app.driver, "body", "Savings Goals", timeout=60)
    assert tabs(app.driver) == ["accounts", "goals", "budget", "transactions"]
    # The others are loaded once you look at them.
    assert len(app.driver.find_elements(By.CSS_SELECTOR, ".tab-content")) == 1
    navigate_to(app.driver, "transactions")
    wait_text(app.driver, '[role="option"]', "Whole Foods Market")


def test_a_plugin_that_is_gone_isnt_reopened(app):
    app.stop()
    app.tl("plugin", "uninstall", "goals")
    app.start()
    wait_for(app.driver, '[data-testid="tab-transactions"]', timeout=60)
    assert tabs(app.driver) == ["accounts", "budget", "transactions"]


def test_switching_a_plugin_off_and_on_needs_no_restart(app):
    driver = app.driver
    query = '[data-testid="sidebar-query"]'
    navigate_to(driver, "query")
    open_settings(driver, "Plugins")
    toggle = "//span[text()='Query Runner']/ancestor::*[contains(@class, 'plugin-item')]//label"
    wait_text(driver, ".plugin-item", "Query Runner")
    driver.find_element(By.XPATH, toggle).click()
    wait_gone(driver, query)
    assert "query" not in tabs(driver)

    driver.find_element(By.XPATH, toggle).click()
    WebDriverWait(driver, 10).until(lambda d: d.find_elements(By.CSS_SELECTOR, query))
    close_settings(driver)
    navigate_to(driver, "query")
    wait_text(driver, "body", "SQL Query")


def test_settings_that_change_at_the_same_time_are_all_kept(app):
    """Like entering the demo while the app saves which tabs are open."""
    driver, path = app.driver, app.dir / "settings.json"
    settings = lambda: json.loads(path.read_text())["app"]
    for i in range(20):
        collapsed = i % 2 == 0
        path.write_text(json.dumps({"app": {**settings(), "demoMode": True}}))
        failed = driver.execute_async_script(
            """
            const done = arguments[arguments.length - 1];
            document.querySelector('.collapse-btn, .expand-btn').click();
            window.__TAURI_INTERNALS__.invoke('disable_demo').then(() => done(null), done);
            """
        )
        assert failed is None
        wait_until("the sidebar is saved", lambda: settings().get("sidebarCollapsed") == collapsed)
        assert settings()["demoMode"] is False, f"back on, attempt {i + 1}"
