"""A year of made-up accounts, transactions, and what somebody made in the plugins."""

import datetime as dt
import json
import random
from pathlib import Path

HERE = Path(__file__).parent
TODAY = dt.date.today()
MONTH = TODAY.replace(day=1)


def month(back):
    """The first day of a month"""
    whole = MONTH.year * 12 + MONTH.month - 1 - back
    return dt.date(whole // 12, whole % 12 + 1, 1)


def sql(value):
    if value is None:
        return "NULL"
    return str(value) if isinstance(value, (int, float)) else "'" + str(value).replace("'", "''") + "'"


# id, name, type, asset or liability, currency, balance
ACCOUNTS = [
    ("chk", "Checking", "checking", "asset", "EUR", 4000),
    ("sav", "Savings", "savings", "asset", "EUR", 12000),
    ("card", "Card", "credit", "liability", "EUR", -700),
    ("nub", "Nubank", "checking", "asset", "BRL", 7000),
    ("cx", "Poupança", "savings", "asset", "BRL", 15000),
]


def money():
    """Accounts and transactions in euros and reais. Some look the same in both."""
    chance = random.Random(4)
    # Something was spent in both on the 1st: that's also this month's data if today is one.
    monthly = [
        ("chk", -900, "Rent", 1, ["rent"]), ("chk", 2600, "Salary", 2, ["income"]),
        ("card", -10.99, "Spotify", 5, ["music"]), ("card", -12.49, "NETFLIX.COM", 7, ["tv"]),
        ("nub", 3100, "Salário", 3, ["income"]), ("nub", -650, "Aluguel", 1, ["rent"]),
        ("nub", -10.99, "Spotify", 5, ["music"]),
    ]
    balances, transactions = [], []
    for back in range(12, -1, -1):
        first = month(back)
        balances += [(account, balance * (1 + back / 50), first) for account, *_, balance in ACCOUNTS]
        month_rows = [(a, amount, what, first + dt.timedelta(days=day - 1), tags) for a, amount, what, day, tags in monthly]
        for account, shop in [("card", "Rewe"), ("nub", "Mercado")]:
            month_rows += [
                (account, -round(chance.uniform(18, 90), 2), shop, first + dt.timedelta(days=3 + 6 * week), ["groceries"])
                for week in range(4)
            ]
        transactions += [row for row in month_rows if row[3] <= TODAY]
    rows = lambda values: ", ".join(f"({', '.join(map(sql, row))})" for row in values)
    tagged = ", ".join(
        f"('t{n}', {sql(a)}, {amount}, {sql(what)}, '{day}', '{day}', [{', '.join(map(sql, tags))}])"
        for n, (a, amount, what, day, tags) in enumerate(transactions)
    )
    return f"""
        INSERT INTO sys_accounts (account_id, name, account_type, classification, currency, is_manual)
        SELECT col0, col1, col2, col3, col4, true FROM (VALUES {rows(ACCOUNTS)});
        INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, source)
        SELECT uuid(), col0, round(col1, 2), col2::TIMESTAMP + INTERVAL 12 HOUR, 'manual' FROM (VALUES {rows(balances)});
        INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date, tags)
        VALUES {tagged}"""


def from_before():
    """What somebody made in the plugins before those knew about currencies"""
    this, last = (month(back).strftime("%Y-%m") for back in (0, 1))
    budget = [("income", "Salary", 5700, ["income"]), ("expense", "Rent", 1500, ["rent"]),
              ("expense", "Groceries", 420, ["groceries"]), ("expense", "Fun", 40, ["music", "tv"])]
    categories = ", ".join(
        f"('{which}{n}', '{which}', '{kind}', '{name}', {expected}, {tags}, {n})"
        for which in (last, this) for n, (kind, name, expected, tags) in enumerate(budget)
    )
    linked = lambda *accounts: sql(json.dumps(
        [{"account_id": a, "allocation_type": "percentage", "allocation_value": 100} for a in accounts]))
    due = (MONTH + dt.timedelta(days=40)).replace(day=5)
    return f"""
        INSERT INTO plugin_budget.categories (category_id, month, type, name, expected, tags, sort_order) VALUES {categories};
        INSERT INTO plugin_budget.rollovers (rollover_id, source_month, from_category, to_category, to_month, amount)
        VALUES ('r1', '{last}', 'Groceries', 'Groceries', '{this}', 25.5);
        INSERT INTO plugin_goals.goals (id, name, target_amount, allocations, starting_balance)
        VALUES ('house', 'House', 50000, {linked("sav", "chk")}, 0), ('rio', 'Rio', 20000, {linked("cx")}, 5000),
               ('bike', 'Bike', 900, NULL, 300);
        INSERT INTO plugin_cashflow.scheduled (id, series_id, description, amount, date)
        VALUES ('rent', NULL, 'Next rent', -900, '{due}');
        UPDATE plugin_emergency_fund.config SET fund_allocations = {linked("sav")}"""
