"""Importing a CSV left in the imports folder, into a new account.

The other way in, picking a file, opens a native dialog that WebDriver can't drive.
"""

import sys

import pytest
from selenium.webdriver.support.ui import WebDriverWait

from helpers import click, click_button, fill, navigate_to, screenshot, wait_text

SEED = {"imports": ["checking.csv"]}


def test_import_from_the_imports_folder(app):
    driver = app.driver
    wait_text(driver, ".modal-overlay", "Files Ready to Import", timeout=60)
    click_button(driver, "Continue", within=".modal-overlay")

    click_button(driver, "Create New Account", within=".modal-overlay")
    fill(driver, '.add-account-form input[placeholder*="Home Equity"]', "Imported Checking")
    click(driver, ".add-account-form .btn-primary")

    # A new account is selected straight away; its columns are detected.
    wait_text(driver, ".import-body", "Imported Checking")
    click_button(driver, "Continue", within=".modal-overlay")
    wait_text(driver, ".preview-table", "Whole Foods Market")
    screenshot(driver, "import-01-preview", delay_seconds=0.3)
    click_button(driver, "Import", within=".modal-actions")

    wait_text(driver, ".done-message", "Imported 13 transactions", timeout=60)
    screenshot(driver, "import-02-done", delay_seconds=0.3)
    click_button(driver, "Done", within=".modal-actions")

    navigate_to(driver, "transactions")
    wait_text(driver, '[role="option"]', "Whole Foods Market")
    assert app.query(
        "SELECT count(*), sum(CASE WHEN description = 'Payroll Deposit' THEN 1 ELSE 0 END) > 0"
        " FROM sys_transactions"
    ) == [[13, True]]


@pytest.mark.xfail(
    sys.platform == "win32",
    reason='ImportModal looks for ".treeline/imports/" with forward slashes',
    strict=True,
)
def test_imported_file_leaves_the_imports_folder(app):
    """Otherwise the app offers the same file again every time it's opened."""
    imports = app.dir / "imports"
    WebDriverWait(app.driver, 10).until(
        lambda _: (imports / "imported" / "checking.csv").exists(),
        f"left behind: {[p.name for p in imports.iterdir()]}",
    )
    assert not (imports / "checking.csv").exists()
