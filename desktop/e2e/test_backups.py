"""Backups, and the questions asked before replacing or deleting anything."""


from helpers import (
    click,
    click_button,
    open_settings,
    screenshot,
    wait_gone,
    wait_text,
    wait_until,
)

SEED = {
    "accounts": [
        {"file": "checking.csv", "name": "Test Checking", "type": "depository"},
    ],
}


def backups(app) -> list[str]:
    return sorted(f.name for f in (app.dir / "backups").glob("*.zip"))


def transactions(app) -> int:
    return app.query("SELECT count(*) FROM sys_transactions")[0][0]


def test_restoring_waits_for_an_answer(app):
    # The app makes one itself, before the sync it does when it starts.
    wait_until("the app's own backup is made", lambda: len(backups(app)) == 1)
    open_settings(app.driver, "Storage")
    wait_text(app.driver, ".backup-list-title", "(1)")
    click_button(app.driver, "Create Backup", within=".settings-main")
    wait_text(app.driver, ".backup-list-title", "(2)")
    everything = transactions(app)
    app.tl("query", "--allow-writes", "DELETE FROM sys_transactions")

    click(app.driver, '.backup-item [title="Restore from this backup"]')
    wait_text(app.driver, ".confirm-modal", "Restore this backup?")
    screenshot(app.driver, "backups-01-restore", delay_seconds=0.3)
    click_button(app.driver, "Cancel", within=".confirm-modal")
    wait_gone(app.driver, ".confirm-modal")
    assert transactions(app) == 0

    click(app.driver, '.backup-item [title="Restore from this backup"]')
    click_button(app.driver, "Restore", within=".confirm-modal")
    wait_text(app.driver, ".toast", "Backup restored")
    assert transactions(app) == everything


def test_deleting_backups_waits_for_an_answer(app):
    before = backups(app)
    assert before
    click_button(app.driver, "Clear All Backups", within=".settings-main")
    wait_text(app.driver, ".confirm-modal", "Delete all backups?")
    assert backups(app) == before
    click_button(app.driver, "Cancel", within=".confirm-modal")
    wait_gone(app.driver, ".confirm-modal")
    assert backups(app) == before

    click_button(app.driver, "Clear All Backups", within=".settings-main")
    click_button(app.driver, "Delete all", within=".confirm-modal")
    wait_text(app.driver, ".toast", "Cleared")
    assert backups(app) == []
