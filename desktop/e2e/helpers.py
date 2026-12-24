"""Reusable helpers for Treeline e2e tests."""

from pathlib import Path

from selenium.common.exceptions import StaleElementReferenceException
from selenium.webdriver.common.by import By
from selenium.webdriver.remote.webdriver import WebDriver
from selenium.webdriver.support import expected_conditions as EC
from selenium.webdriver.support.ui import WebDriverWait

import time

SCREENSHOT_DIR = Path(__file__).resolve().parent / "screenshots"


def screenshot(driver: WebDriver, name: str, delay_seconds: float = 0):
    """Save a screenshot with the given name."""
    SCREENSHOT_DIR.mkdir(exist_ok=True)
    filepath = SCREENSHOT_DIR / f"{name}.png"
    
    time.sleep(delay_seconds)
    driver.save_screenshot(str(filepath))
    print(f"  Screenshot: {filepath}")


def dismiss_modals(driver: WebDriver, timeout=3):
    """Dismiss any modal overlay (e.g. What's New)."""
    try:
        wait = WebDriverWait(driver, timeout)
        modal = wait.until(EC.presence_of_element_located((By.CSS_SELECTOR, ".modal-overlay")))
        btn = modal.find_element(By.CSS_SELECTOR, ".modal-actions button")
        btn.click()
        WebDriverWait(driver, 3).until(EC.invisibility_of_element(modal))
    except Exception:
        pass  # No modal


def navigate_to(driver: WebDriver, view_id: str, timeout=10):
    """Click a sidebar item and wait for its tab to appear."""
    btn = driver.find_element(By.CSS_SELECTOR, f'[data-testid="sidebar-{view_id}"]')
    btn.click()
    wait = WebDriverWait(driver, timeout)
    wait.until(EC.presence_of_element_located((By.CSS_SELECTOR, f'[data-testid="tab-{view_id}"]')))


def testid(driver: WebDriver, test_id: str):
    """Find an element by data-testid."""
    return driver.find_element(By.CSS_SELECTOR, f'[data-testid="{test_id}"]')


def wait_for(driver: WebDriver, css: str, timeout=30):
    """Wait until an element is visible, and return it."""
    return WebDriverWait(driver, timeout).until(
        EC.visibility_of_element_located((By.CSS_SELECTOR, css))
    )


def wait_gone(driver: WebDriver, css: str, timeout=30):
    WebDriverWait(driver, timeout).until(
        EC.invisibility_of_element_located((By.CSS_SELECTOR, css))
    )


def wait_text(driver: WebDriver, css: str, text: str, timeout=30):
    """Wait until some element matching css contains text, and return it."""

    def find(d):
        for el in d.find_elements(By.CSS_SELECTOR, css):
            try:
                if text in el.text:
                    return el
            except StaleElementReferenceException:
                pass
        return False

    return WebDriverWait(driver, timeout).until(find, f"no {css} containing {text!r}")


def click_button(driver: WebDriver, text: str, within="body", timeout=30):
    """Click the button with this text, once it's enabled."""

    def find(d):
        for el in d.find_elements(By.CSS_SELECTOR, f"{within} button"):
            try:
                if text in el.text and el.is_enabled():
                    return el
            except StaleElementReferenceException:
                pass
        return False

    WebDriverWait(driver, timeout).until(find, f"no enabled button {text!r}").click()


def fill(driver: WebDriver, css: str, text: str, timeout=30):
    field = wait_for(driver, css, timeout)
    field.clear()
    field.send_keys(text)


def open_settings(driver: WebDriver, section: str):
    """Open Settings at a section, e.g. "Storage"."""
    click_button(driver, "Settings", within=".sidebar-footer")
    click_button(driver, section, within=".settings-nav")
