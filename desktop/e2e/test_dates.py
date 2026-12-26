"""Days are the user's own, also at the hours when it's another day in London."""

from datetime import date, datetime, timezone

from helpers import click, click_button, navigate_to, open_settings, wait_for, wait_gone, wait_text

SEED = {
    "accounts": [{"file": "checking.csv", "name": "Checking", "type": "depository"}],
    "settings": {"lastSyncDate": "2026-04-05"},
}

# Late in the evening west of London, and just after midnight east of it
SET_CLOCK = """
const RealDate = Date;
const now = new RealDate();
now.setHours(now.getTimezoneOffset() > 0 ? 23 : 0, 30, 0, 0);
const shift = now.getTime() - RealDate.now();
window.Date = class extends RealDate {
  constructor(...args) {
    super(...(args.length ? args : [RealDate.now() + shift]));
  }
  static now() { return RealDate.now() + shift; }
};
"""


def suggested(driver, css: str) -> str:
    return wait_for(driver, css).get_property("value")


def test_dialogs_suggest_today(app):
    driver = app.driver
    navigate_to(driver, "accounts")
    wait_text(driver, "body", "Checking")
    driver.execute_script(SET_CLOCK)
    today = date.today().isoformat()

    click_button(driver, "Add Balance")
    assert suggested(driver, "#date-input") == today
    click_button(driver, "Cancel", within=".modal-overlay")
    wait_gone(driver, "#date-input")
    click_button(driver, "Recalculate")
    assert suggested(driver, "#known-date") == today
    click_button(driver, "Cancel", within=".modal-overlay")
    wait_gone(driver, "#known-date")

    navigate_to(driver, "transactions")
    wait_text(driver, '[role="option"]', "Trader Joes")
    click(driver, ".overflow-menu-btn")
    click_button(driver, "Add Transaction")
    assert suggested(driver, "#add-date") == today
    click_button(driver, "Cancel", within=".modal-overlay")
    wait_gone(driver, "#add-date")


def test_settings_show_the_day_of_the_last_sync(app):
    open_settings(app.driver, "General")
    wait_text(app.driver, ".setting-value", "April 5, 2026")
    click(app.driver, '[aria-label="Close settings"]')


def test_a_sync_by_another_device_counts_too(app):
    # It comes with the data, not with the settings.
    now = datetime.now(timezone.utc)
    app.tl(
        "query",
        "--allow-writes",
        "INSERT INTO sys_integrations (integration_name, integration_settings, last_synced_at) "
        f"VALUES ('simplefin', '{{}}', '{now:%Y-%m-%d %H:%M:%S}')",
    )
    open_settings(app.driver, "General")
    today = date.today()
    wait_text(app.driver, ".setting-value", f"{today:%B} {today.day}, {today.year}")
    click(app.driver, '[aria-label="Close settings"]')
