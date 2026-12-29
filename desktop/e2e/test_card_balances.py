"""What's owed on a card is typed as a plain number, and stored as negative."""

from datetime import date

from helpers import click, click_button, fill, navigate_to, wait_for, wait_gone, wait_text

SEED = {"sql": ["cards.sql"], "imports": ["credit_card.csv"]}

OWED = "Amount owed (will be stored as negative)"
MODAL = ".modal-overlay"


def saved(app, account, order="created_at DESC"):
    sql = (
        "SELECT s.balance::DOUBLE FROM sys_balance_snapshots s JOIN sys_accounts a USING (account_id) "
        f"WHERE a.name = '{account}' ORDER BY s.{order}"
    )
    return [row[0] for row in app.query(sql)]


def in_box(driver, css):
    return wait_for(driver, css).get_property("value")


def new_card(driver, name, balance):
    fill(driver, ".add-account-form input", name)
    click_button(driver, "Credit card", within=".add-account-form")
    wait_text(driver, ".add-account-form", "What you owe today")
    fill(driver, ".add-account-form input[placeholder='0.00']", balance)


def open_account(driver, name):
    click(driver, ".row", name)
    wait_text(driver, ".detail-name", name)


def test_importing(app):
    driver = app.driver
    wait_text(driver, MODAL, "Files Ready to Import", timeout=60)
    click_button(driver, "Continue", within=MODAL)
    click(driver, ".modal-overlay button", "Create")
    new_card(driver, "Amex", "$1,234.56")
    click(driver, ".form-actions .btn-primary")
    wait_text(driver, ".context-bar", "Amex")
    assert saved(app, "Amex") == [-1234.56]

    # The wrong one after all
    click_button(driver, "Change", within=".context-item")
    click(driver, ".account-option", "Visa")
    click_button(driver, "Continue", within=MODAL)
    wait_text(driver, ".anchor-balance-section", OWED)
    fill(driver, "#anchor-balance", "425")
    wait_text(driver, ".preview-body .preview-balance", "-$425.00")
    click_button(driver, "Import", within=".modal-actions")
    wait_text(driver, ".done-message", "Imported", timeout=60)
    assert saved(app, "Visa", "snapshot_time DESC")[1] == -425
    assert max(saved(app, "Visa")) < 0


def test_adding_an_account(app):
    app.restart()
    driver = app.driver
    navigate_to(driver, "accounts")
    click_button(driver, "+ Add Account")
    new_card(driver, "Discover", "500")
    click(driver, ".form-actions .btn-primary")
    wait_text(driver, ".detail-name", "Discover")
    assert saved(app, "Discover") == [-500]
    # As of today, also when it's already tomorrow in London.
    wait_text(driver, ".snapshot-date", date.today().isoformat())


def test_adding_a_balance(app):
    driver = app.driver
    open_account(driver, "Visa")
    click(driver, ".snapshots-btn", "Add Balance")
    wait_text(driver, MODAL, OWED)
    assert in_box(driver, "#balance-input") == "425.00"
    fill(driver, "#balance-input", "500")
    click_button(driver, "Save Balance", within=MODAL)
    wait_gone(driver, "#balance-input")
    assert saved(app, "Visa")[0] == -500
    wait_text(driver, ".detail-balance", "$500.00")
    assert "-" not in wait_text(driver, ".row", "Visa").text


def test_recalculating(app):
    driver = app.driver
    open_account(driver, "Discover")
    click(driver, ".snapshots-btn", "Recalculate")
    wait_text(driver, MODAL, OWED)
    fill(driver, "#balance-input", "600")
    click_button(driver, "Preview", within=MODAL)
    wait_text(driver, ".balance-cell", "-$600.00")
    click_button(driver, "Apply", within=MODAL)
    wait_gone(driver, MODAL)
    assert saved(app, "Discover") == [-600]


def test_an_overpaid_card_doesnt_look_like_a_debt(app):
    driver = app.driver
    assert "+$20.00" in wait_text(driver, ".row", "Overpaid").text
    open_account(driver, "Overpaid")
    wait_text(driver, ".detail-balance", "+$20.00")
    # Saving it again as it is would make it a debt.
    click(driver, ".snapshots-btn", "Add Balance")
    assert in_box(driver, "#balance-input") == ""
    click_button(driver, "Cancel", within=MODAL)


def test_an_overdrawn_account_stays_negative(app):
    driver = app.driver
    open_account(driver, "Overdrawn")
    wait_text(driver, ".detail-balance", "-$50.00")
    click(driver, ".snapshots-btn", "Add Balance")
    assert OWED not in wait_text(driver, MODAL, "Add Balance").text
    assert in_box(driver, "#balance-input") == "-50.00"
    click_button(driver, "Save Balance", within=MODAL)
    wait_gone(driver, "#balance-input")
    assert saved(app, "Overdrawn") == [-50, -50]
