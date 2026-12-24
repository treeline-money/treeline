"""Connecting a real bank feed from the welcome screen, with SimpleFIN's public
demo account. Needs the internet, so it only runs with `pytest -m live`.
"""

import re
import urllib.request

import pytest

from helpers import click_button, fill, navigate_to, screenshot, wait_for, wait_gone, wait_text

pytestmark = pytest.mark.live

SEED = {"first_run": True}

DEMO_PAGE = "https://beta-bridge.simplefin.org/info/developers"


def demo_setup_token() -> str:
    """The demo page issues a new single-use token on every load."""
    # Python's default client name is turned away with a 403.
    request = urllib.request.Request(DEMO_PAGE, headers={"User-Agent": "ui-test/1.0"})
    page = urllib.request.urlopen(request, timeout=30).read().decode()
    return re.search(r"aHR0cHM6[A-Za-z0-9+/=]{50,}", page).group()


def test_connect_simplefin(app):
    driver = app.driver
    wait_for(driver, ".welcome-modal", timeout=60)
    click_button(driver, "Connect Bank", within=".welcome-modal")
    wait_for(driver, ".integration-card")
    click_button(driver, "Connect SimpleFIN", within=".settings-main")

    fill(driver, "#setup-token", demo_setup_token())
    click_button(driver, "Connect", within=".sub-modal-actions")
    wait_text(driver, ".setup-accounts-intro", "Found", timeout=90)
    screenshot(driver, "live-01-accounts", delay_seconds=0.3)

    click_button(driver, "Start Syncing", within=".sub-modal-actions")
    wait_gone(driver, ".sub-modal", timeout=30)
    wait_text(driver, ".toast", "account", timeout=120)
    screenshot(driver, "live-02-synced", delay_seconds=0.3)

    [[accounts, transactions]] = app.query(
        "SELECT (SELECT count(*) FROM sys_accounts), (SELECT count(*) FROM sys_transactions)"
    )
    assert accounts > 0 and transactions > 0
