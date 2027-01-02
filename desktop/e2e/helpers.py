"""Reusable helpers for Treeline e2e tests."""

import os
from contextlib import contextmanager
from pathlib import Path

from selenium.common.exceptions import WebDriverException
from selenium.webdriver.common.action_chains import ActionChains
from selenium.webdriver.common.by import By
from selenium.webdriver.remote.webdriver import WebDriver
from selenium.webdriver.support import expected_conditions as EC
from selenium.webdriver.support.ui import WebDriverWait

import time

SCREENSHOT_DIR = Path(__file__).resolve().parent / "screenshots"


# GitHub's Intel Mac is many times slower than a computer somebody works on, above all with
# several apps at once. It only matters for what fails anyway.
PATIENCE = 4 if os.environ.get("CI") else 1


def waiting(driver: WebDriver, seconds: float) -> WebDriverWait:
    return WebDriverWait(driver, seconds * PATIENCE)


def screenshot(driver: WebDriver, name: str, delay_seconds: float = 0):
    """Save a screenshot with the given name."""
    SCREENSHOT_DIR.mkdir(exist_ok=True)
    filepath = SCREENSHOT_DIR / f"{name}.png"

    time.sleep(delay_seconds)
    # The app pauses animations while its window is in the background, which
    # leaves messages that fade in invisible.
    driver.execute_script(
        "document.getAnimations().forEach((a) => { try { a.finish() } catch { /* endless */ } })"
    )
    driver.save_screenshot(str(filepath))
    print(f"  Screenshot: {filepath}")


def dismiss_modals(driver: WebDriver, timeout=3):
    """Dismiss any modal overlay (e.g. What's New)."""
    try:
        wait = waiting(driver, timeout)
        modal = wait.until(EC.presence_of_element_located((By.CSS_SELECTOR, ".modal-overlay")))
        btn = modal.find_element(By.CSS_SELECTOR, ".modal-actions button")
        btn.click()
        waiting(driver, 3).until(EC.invisibility_of_element(modal))
    except Exception:
        pass  # No modal


def navigate_to(driver: WebDriver, view_id: str, timeout=60):
    """Click a sidebar item, once the app has loaded, and wait for its tab."""
    click(driver, f'[data-testid="sidebar-{view_id}"]', timeout=timeout)
    # Present, not visible: in a short window the tabs can be scrolled away.
    waiting(driver, 30).until(
        EC.presence_of_element_located((By.CSS_SELECTOR, f'[data-testid="tab-{view_id}"]'))
    )


def testid(driver: WebDriver, test_id: str):
    """Find an element by data-testid."""
    return driver.find_element(By.CSS_SELECTOR, f'[data-testid="{test_id}"]')


def wait_for(driver: WebDriver, css: str, timeout=30):
    """Wait until an element is visible, and return it."""
    return waiting(driver, timeout).until(
        EC.visibility_of_element_located((By.CSS_SELECTOR, css))
    )


def wait_gone(driver: WebDriver, css: str, timeout=30):
    waiting(driver, timeout).until(
        EC.invisibility_of_element_located((By.CSS_SELECTOR, css))
    )


def wait_until(what: str, check, timeout=120):
    """Wait for something that happens outside the page, such as in a file. The
    app looks for changes on a hub every 15 seconds."""
    deadline = time.time() + timeout * PATIENCE
    while not check():
        assert time.time() < deadline, f"waited too long until {what}"
        time.sleep(0.5)


@contextmanager
def page_restarts(driver: WebDriver):
    """The app starts over during this block. What's opened before it has done so
    gets closed again."""
    driver.execute_script("window.beforeRestart = true")
    yield

    def restarted(d):
        try:
            return d.execute_script(
                "return !window.beforeRestart && document.readyState === 'complete'"
            )
        except WebDriverException:
            return False

    # Making the demo's data takes half a minute on GitHub's Intel Macs, and more when they're busy.
    waiting(driver, 180).until(restarted, "the app didn't start over")


def _find(driver: WebDriver, css: str, text: str):
    """The first element matching css that contains text. Elements that get
    replaced while we look are skipped: the next poll sees their replacement."""
    for el in driver.find_elements(By.CSS_SELECTOR, css):
        try:
            if text in el.text:
                return el
        except WebDriverException:
            pass
    return None


def wait_text(driver: WebDriver, css: str, text: str, timeout=30):
    """Wait until some element matching css contains text, and return it."""
    return waiting(driver, timeout).until(
        lambda d: _find(d, css, text), f"no {css} containing {text!r}"
    )


def click(driver: WebDriver, css: str, text: str = "", timeout=30):
    """Click the first enabled element matching css that contains text."""

    def attempt(d):
        el = _find(d, css, text)
        try:
            if el is None or not el.is_enabled():
                return False
            el.click()
            return True
        except WebDriverException:
            return False

    waiting(driver, timeout).until(attempt, f"couldn't click {css} {text!r}")


def click_button(driver: WebDriver, text: str, within="body", timeout=30):
    click(driver, f"{within} button", text, timeout)


def press(driver: WebDriver, key: str):
    """Press a key like Enter. send_keys() on an element types it as a character."""
    ActionChains(driver).send_keys(key).perform()


def fill(driver: WebDriver, css: str, text: str, timeout=30):
    field = wait_for(driver, css, timeout)
    field.clear()
    field.send_keys(text)


def open_settings(driver: WebDriver, section: str):
    """Open Settings at a section, e.g. "Storage"."""
    click_button(driver, "Settings", within=".sidebar-footer", timeout=60)
    click_button(driver, section, within=".settings-nav")


def close_settings(driver: WebDriver):
    click(driver, '[aria-label="Close settings"]')
    wait_gone(driver, ".settings-main")
