"""Each plugin keeps currencies apart, also what somebody made before it knew about them."""

import re

import pytest
from selenium.webdriver.common.by import By

import plugin_data
from helpers import click, click_button, fill, navigate_to, wait_for, wait_gone, wait_text, wait_until

SEED = {
    "settings": {"currency": "EUR"},
    "plugins": ["budget", "goals", "subscriptions", "cashflow", "emergency-fund", "net-worth"],
}
VIEWS = {
    "budget": ".budget-view", "goals": ".view", "subscriptions": ".subscriptions-view",
    "cashflow-view": ".cashflow-view", "emergency-fund": ".emergency-fund-view", "net-worth": ".nw-view",
}
THIS = plugin_data.month(0).strftime("%Y-%m")
LAST = plugin_data.month(1).strftime("%Y-%m")


def said(driver, view):
    text = driver.find_element(By.CSS_SELECTOR, VIEWS[view]).text
    return re.sub(r"[   ]+", " ", text)


def shows(driver, view, *texts):
    wait_until(f"{view} with {texts}", lambda: all(t in said(driver, view) for t in texts), timeout=30)


def euros(amount):
    return f"{amount:,.2f} €".translate(str.maketrans(",.", ".,"))


def reais(amount):
    return f"{amount:,.2f} R$".translate(str.maketrans(",.", ".,"))


def tab(driver, view, currency):
    click(driver, f"{VIEWS[view]} .currency-tab", currency)
    wait_text(driver, f"{VIEWS[view]} .currency-tab.on", currency)


def one(app, query):
    return app.query(query)[0][0]


def spent(app, tag, currency, month=THIS):
    return float(one(app, f"""SELECT coalesce(sum(-amount), 0)::DOUBLE FROM transactions WHERE list_contains(tags, '{tag}')
        AND currency = '{currency}' AND strftime(transaction_date, '%Y-%m') = '{month}'"""))


@pytest.fixture(scope="module", autouse=True)
def made_before(app):
    """The plugins make their tables, and then there's a year of data without currencies in them."""
    for view, css in VIEWS.items():
        navigate_to(app.driver, view)
        wait_for(app.driver, css)
    wait_until("a fund", lambda: one(app, "SELECT count(*) FROM plugin_emergency_fund.config") == 1)
    app.stop()
    for sql in (plugin_data.money(), plugin_data.from_before()):
        path = app.dir / "seed.sql"
        path.write_text(sql, encoding="utf-8")
        app.tl("query", "--allow-writes", "--file", str(path))
    app.start()


def test_a_goal_is_in_the_currency_of_its_accounts(app):
    driver = app.driver
    navigate_to(driver, "goals")
    shows(driver, "goals", "House", "Rio")
    assert dict(app.query("SELECT id, currency FROM plugin_goals.goals")) == {"house": "EUR", "rio": "BRL", "bike": "EUR"}
    shows(driver, "goals", euros(16000), euros(50000), reais(15000), reais(20000), euros(300))

    # A new one can only have accounts in its own currency.
    click(driver, ".header button", "+ New Goal")
    fill(driver, ".modal input[placeholder^='e.g.']", "Carnaval")
    fill(driver, ".modal input[type=number]", "3000")
    accounts = lambda: [o.text for o in driver.find_elements(By.CSS_SELECTOR, ".modal .allocation-account option")]
    click(driver, ".allocations-header button")
    assert [a.split(" (")[0] for a in accounts()] == ["Card", "Checking", "Savings"]
    driver.execute_script("""const c = [...document.querySelectorAll('.modal .form-label select')][0];
        c.value = 'BRL'; c.dispatchEvent(new Event('change', {bubbles: true}))""")
    wait_until("no accounts", lambda: not accounts())
    click(driver, ".allocations-header button")
    assert [a.split(" (")[0] for a in accounts()] == ["Nubank", "Poupança"]
    click_button(driver, "Create Goal", within=".modal")
    shows(driver, "goals", "Carnaval", reais(7000), reais(3000))
    assert one(app, "SELECT currency FROM plugin_goals.goals WHERE name = 'Carnaval'") == "BRL"


def test_the_same_subscription_in_two_currencies_is_two(app):
    driver = app.driver
    navigate_to(driver, "subscriptions")
    shows(driver, "subscriptions", "Spotify", "NETFLIX.COM", euros(10.99), "Rent")
    assert "R$" not in said(driver, "subscriptions") and "Aluguel" not in said(driver, "subscriptions")
    charges = one(app, "SELECT count(*) FROM transactions WHERE description = 'Spotify' AND currency = 'EUR'")
    wait_text(driver, ".subscriptions-view tr", "Spotify").click()
    wait_until("only those", lambda: f"Occurrences {charges}" in said(driver, "subscriptions").replace("\n", " "))
    tab(driver, "subscriptions", "BRL")
    shows(driver, "subscriptions", "Spotify", reais(10.99), "Aluguel")
    assert "€" not in said(driver, "subscriptions") and "NETFLIX" not in said(driver, "subscriptions")


def test_cash_flow_starts_with_accounts_in_the_same_currency(app):
    driver = app.driver
    navigate_to(driver, "cashflow-view")
    shows(driver, "cashflow-view", "Next rent", euros(-900))
    assert "Nubank" not in said(driver, "cashflow-view") and "R$" not in said(driver, "cashflow-view")
    before = said(driver, "cashflow-view")
    tab(driver, "cashflow-view", "BRL")
    shows(driver, "cashflow-view", "Nubank", "No scheduled items", reais(7000))
    assert "Checking" not in said(driver, "cashflow-view")
    click(driver, ".cashflow-view .add-btn")
    fill(driver, ".modal input[placeholder^='e.g.']", "Feira")
    fill(driver, ".modal input[type=number]", "80")
    click_button(driver, "Add", within=".modal-footer")
    shows(driver, "cashflow-view", "Feira", reais(-80), reais(6920))
    click(driver, ".cashflow-view .account-chip", "Poupança")
    shows(driver, "cashflow-view", reais(22000))

    tab(driver, "cashflow-view", "EUR")
    wait_until("the same as before", lambda: said(driver, "cashflow-view") == before)
    assert sorted(app.query("SELECT description, currency FROM plugin_cashflow.scheduled")) == [["Feira", "BRL"], ["Next rent", "EUR"]]
    tab(driver, "cashflow-view", "BRL")
    shows(driver, "cashflow-view", reais(22000))


def test_each_currency_has_an_emergency_fund(app):
    driver = app.driver
    navigate_to(driver, "emergency-fund")
    shows(driver, "emergency-fund", euros(12000))
    assert "R$" not in said(driver, "emergency-fund") and "Nubank" not in said(driver, "emergency-fund")
    # As soon as it's there, before the page has loaded everything of this fund
    driver.execute_script("""
        const watch = new MutationObserver(() => {
            const row = [...document.querySelectorAll(".emergency-fund-view .fund-account-row")].find((r) => r.innerText.includes("Poupança"));
            if (!row) return;
            watch.disconnect();
            row.querySelector("input[type=checkbox]").click();
        });
        watch.observe(document.querySelector(".emergency-fund-view"), { childList: true, subtree: true, characterData: true });
    """)
    tab(driver, "emergency-fund", "BRL")
    shows(driver, "emergency-fund", reais(15000), "Nubank")
    assert "€" not in said(driver, "emergency-fund") and "Savings" not in said(driver, "emergency-fund")
    funds = "SELECT currency, json_extract_string(fund_allocations, '$[0].account_id') FROM plugin_emergency_fund.config ORDER BY 1"
    wait_until("two funds", lambda: app.query(funds) == [["BRL", "cx"], ["EUR", "sav"]], timeout=20)
    tab(driver, "emergency-fund", "EUR")
    shows(driver, "emergency-fund", euros(12000))


def test_net_worth_has_both(app):
    driver = app.driver
    navigate_to(driver, "net-worth")
    shows(driver, "net-worth", euros(15300), reais(22000))


BUDGET = "SELECT month, name, expected::DOUBLE, currency FROM plugin_budget.categories WHERE currency = '{}' ORDER BY ALL"
ROLLOVERS = "SELECT from_category, amount::DOUBLE FROM plugin_budget.rollovers WHERE currency = '{}' ORDER BY ALL"


def test_a_budget_only_counts_its_own_currency(app):
    driver = app.driver
    navigate_to(driver, "budget")
    shows(driver, "budget", "Groceries", euros(spent(app, "groceries", "EUR")), euros(spent(app, "rent", "EUR")))
    assert "R$" not in said(driver, "budget")
    assert len(app.query(BUDGET.format("EUR"))) == 8 and app.query(ROLLOVERS.format("EUR")) == [["Groceries", 25.5]]
    assert one(app, "SELECT count(*) FROM plugin_budget.categories WHERE currency IS NULL") == 0


def add_category(driver, name, expected, tags):
    click_button(driver, "Add Category", within=".budget-view") if "No budget categories" in said(driver, "budget") \
        else driver.execute_script("""const v = document.querySelector('.budget-view'); v.focus();
            v.dispatchEvent(new KeyboardEvent('keydown', {key: 'a', bubbles: true}))""")
    form = wait_for(driver, ".modal")
    fields = [f for f in form.find_elements(By.CSS_SELECTOR, "input") if f.get_attribute("type") in ("text", "number")]
    for field, value in zip(fields, [name, expected, tags]):
        field.clear()
        field.send_keys(value)
    click(driver, ".modal .btn.primary")
    wait_gone(driver, ".modal")


def test_changing_one_budget_leaves_the_other_alone(app):
    driver = app.driver
    euro_budget, euro_rollovers = app.query(BUDGET.format("EUR")), app.query(ROLLOVERS.format("EUR"))
    before = said(driver, "budget")
    tab(driver, "budget", "BRL")
    shows(driver, "budget", "No budget categories")
    # Also with the same name
    add_category(driver, "Rent", "700", "rent")
    shows(driver, "budget", "Rent", reais(700), reais(spent(app, "rent", "BRL")))
    add_category(driver, "Groceries", "500", "groceries")
    shows(driver, "budget", "Groceries", reais(spent(app, "groceries", "BRL")))
    assert "€" not in said(driver, "budget")
    assert app.query(BUDGET.format("BRL")) == [[THIS, "Groceries", 500, "BRL"], [THIS, "Rent", 700, "BRL"]]
    assert app.query(BUDGET.format("EUR")) == euro_budget
    # The rollover in euros isn't one in reais.
    assert "25,50" not in said(driver, "budget")

    click(driver, ".budget-view .reset-btn")
    wait_for(driver, ".modal")
    click_button(driver, "Delete Budget", within=".modal")
    shows(driver, "budget", "No budget categories")
    assert app.query(BUDGET.format("BRL")) == []
    assert app.query(BUDGET.format("EUR")) == euro_budget and app.query(ROLLOVERS.format("EUR")) == euro_rollovers
    tab(driver, "budget", "EUR")
    wait_until("the same as before", lambda: said(driver, "budget") == before)


def test_what_matched_which_category(app):
    """For the checks, and for AIs: the reais in "rent" aren't in the budget in euros."""
    rows = app.query(f"SELECT currency, tags[1], match_count FROM plugin_budget.coverage('{THIS}') WHERE tags[1] = 'rent' ORDER BY 1")
    assert rows == [["BRL", "rent", 0], ["EUR", "rent", 1]]
