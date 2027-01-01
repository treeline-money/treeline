#!/usr/bin/env python3
"""A made-up family that uses Treeline for months, to find bugs nobody reports.

It has a made-up bank, two computers and a hub, all real `tl` programs in a folder
that's thrown away. Day after day they do random things: sync, edit, split, import,
undo, restore a backup, get interrupted halfway. This script keeps its own books. It
knows what the bank sent and what everybody did, so after every step it knows what
each computer should have, and compares.

What's right comes from BEHAVIOR.md, not from the code. If this fails, then either
Treeline is wrong, or a rule in here is.

    cargo build -p treeline-cli && cargo build -p treeline-core --example as_the_app
    python3 scripts/household.py                      # 8 families, 60 days each
    python3 scripts/household.py --seed 123           # the same family again
    python3 scripts/household.py --minutes 60         # as many as fit

It never touches the real ~/.treeline, the keychain, or a real bank.
"""

import argparse
import base64
import collections
import contextlib
import copy
import datetime as dt
import hashlib
import http.server
import json
import os
import random
import re
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SHOPS = ["Corner Coffee", "Whole Foods", "Shell Gas", "Joe's Diner", "Café Zoë", "Rent, May", "Payroll",
         "AMZN Mktp", '12" Pizza', "Zoo; tickets", "Water & Power", "Gym"]
TAGS = ["food", "kid's stuff", "home, garden", "trip", "work"]
# What a rule can look for, in SQL and in here
CONDITIONS = {
    "description ILIKE '%coffee%'": lambda t: "coffee" in (t["description"] or "").lower(),
    "description ILIKE '%joe''s%'": lambda t: "joe's" in (t["description"] or "").lower(),
    "amount < -100": lambda t: Decimal(t["amount"]) < -100,
    "amount > 0 -- money in": lambda t: Decimal(t["amount"]) > 0,
}


CURRENCIES = ["USD", "EUR", "BRL", "CAD", "JPY"]
with open(os.path.join(ROOT, "docs/src/content/docs/ai-agents/query-cookbook.mdx"), encoding="utf-8") as f:
    NET_WORTH = f.read().split("\n## Net worth right now\n")[1].split("```sql\n")[1].split("```")[0]


class Wrong(Exception):
    """Treeline did something it shouldn't."""


def money(value):
    return str(Decimal(value).quantize(Decimal("0.01")))


# --- The bank ---------------------------------------------------------------------


class Bank:
    """Knows everything about its accounts. Answers like Lunch Flow or SimpleFIN does."""

    def __init__(self, rng, first_day, days, provider, currencies=1):
        self.today, self.provider = first_day, provider
        # A first sync with SimpleFIN goes 90 days back. Here, it always gets everything.
        history = 120 if provider == "lunchflow" else 85 - days
        self.accounts, self.transactions, self.down = {}, {}, {}
        # Half of them have everything in dollars, like most families. SimpleFIN can also have points.
        several = rng.random() < (0.5 if currencies <= 1 else 1)
        choice = CURRENCIES + ["https://www.example.com/flight-miles"] * (provider == "simplefin")
        # Lunch Flow says it with the account, or only along with the balance.
        self.says_currency = rng.random() < (0.7 if currencies <= 1 else 0.4)
        for i, (name, kind) in enumerate([("Checking", "asset"), ("Savings", "asset"), ("Visa", "liability")]):
            number = str(100 + i)
            opening = Decimal(rng.randint(-90000, 900000)) / 100
            currency = rng.choice(choice) if several else "USD"
            self.accounts[number] = {"name": name, "kind": kind, "opening": opening, "currency": currency}
            busy = [0.9, 0.15, 0.6][i]
            for d in range(-history, days + 1):
                day = first_day + dt.timedelta(days=d)
                while rng.random() < busy / 2:
                    tx_id = f"{number}-{len(self.transactions)}"
                    # Until it's settled it's pending, and Treeline shouldn't see it.
                    self.transactions[tx_id] = {
                        "account": number, "date": str(day), "settled": day + dt.timedelta(days=rng.choice([0, 0, 1, 2, 5])),
                        "amount": money(Decimal(rng.choice([-450, -1299, -8550, -18075, 250000])) / 100 + rng.randint(-3, 3)),
                        "description": rng.choice(SHOPS), "merchant": "Some shop"}
            # A bank you have to sign in to again: some do that for weeks.
            if rng.random() < 0.5:
                start = rng.randint(3, max(4, days - 8))
                self.down[number] = (first_day + dt.timedelta(days=start),
                                     first_day + dt.timedelta(days=start + rng.choice([2, 6, 12, 20])))
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), self.handler())
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}/" + ("api/v1" if provider == "lunchflow" else "simplefin")

    def is_down(self, number):
        start, end = self.down.get(number, (None, None))
        return start is not None and start <= self.today < end

    def known_until(self, number):
        """SimpleFIN goes on with what it had before the bank asked for a new sign-in."""
        return self.down[number][0] - dt.timedelta(days=1) if self.is_down(number) else self.today

    def known_currency(self, number, before="USD"):
        """What Treeline can know about it now."""
        silent = self.provider == "lunchflow" and not self.says_currency and self.is_down(number)
        return before if silent else self.accounts[number]["currency"]

    def settled(self, number):
        day = self.known_until(number)
        return {i: t for i, t in self.transactions.items() if t["account"] == number and t["settled"] <= day}

    def balance(self, number):
        return money(self.accounts[number]["opening"] + sum(Decimal(t["amount"]) for t in self.settled(number).values()))

    def handler(bank):  # noqa: N805
        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                url = urllib.parse.urlparse(self.path)
                every = urllib.parse.parse_qs(url.query)
                asked = {k: v[0] for k, v in every.items()}
                if url.path == "/simplefin/accounts":
                    self.say(200, json.dumps(bank.simplefin(asked, every.get("account", bank.accounts))))
                    return
                status, body = bank.answer(url.path.removeprefix("/api/v1").strip("/").split("/"), asked)
                self.say(status, json.dumps(body))

            def do_POST(self):
                """SimpleFIN gives the real address for a setup token."""
                self.say(200, bank.url.replace("http://", "http://me:secret@"))

            def say(self, status, text):
                data = text.encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                try:
                    self.wfile.write(data)
                except OSError:
                    pass  # Whoever asked was interrupted

        return Handler

    def answer(self, parts, asked):
        if parts == ["accounts"]:
            rows = [{"id": int(n), "name": a["name"], "institution_name": "First Bank", "status": "ACTIVE"}
                    | ({"currency": a["currency"]} if self.says_currency else {})
                    for n, a in self.accounts.items()]
            return 200, {"accounts": rows, "total": len(rows)}
        number, what = parts[1], parts[2]
        if self.is_down(number):
            return 503, {"error": "Sign in to your bank again"}
        if what == "balance":
            return 200, {"balance": {"amount": float(self.balance(number)), "currency": self.accounts[number]["currency"]}}
        rows = [{"id": i, "accountId": number, "amount": float(t["amount"]), "currency": self.accounts[number]["currency"], "date": t["date"],
                 "merchant": t["merchant"], "description": t["description"], "isPending": False}
                for i, t in self.settled(number).items()
                if asked.get("from", "") <= t["date"] <= asked.get("to", "9999")]
        return 200, {"transactions": rows, "total": len(rows)}


    def simplefin(self, asked, numbers):
        problems, accounts = [], []
        at = lambda day: int(dt.datetime.combine(day, dt.time(12), dt.timezone.utc).timestamp())
        first, last = int(asked.get("start-date", 0)), int(asked.get("end-date", 0))
        if first and last - first > 45 * 86400:
            problems.append({"code": "gen.api", "msg": "Requested date range exceeds recommended range of 45 days. In the future, this may be capped."})
        for n, a in ((n, a) for n, a in self.accounts.items() if n in numbers):
            if self.is_down(n):
                problems.append({"code": "con.auth", "msg": f"Sign in to {a['name']} again", "conn_id": f"c-{n}"})
            posted = {i: at(dt.date.fromisoformat(t["date"])) for i, t in self.settled(n).items()}
            rows = [{"id": i, "posted": when, "amount": self.transactions[i]["amount"], "description": self.transactions[i]["description"]}
                    for i, when in posted.items() if first <= when <= last]
            accounts.append({"id": n, "conn_id": f"c-{n}", "name": a["name"], "currency": a["currency"], "balance": self.balance(n),
                             "balance-date": at(self.known_until(n)), "transactions": rows})
        return {"errlist": problems, "connections": [{"conn_id": f"c-{n}", "name": "First Bank"} for n in self.accounts], "accounts": accounts}


class Paper:
    """An account whose bank only offers files to download."""

    def __init__(self, rng, first_day, days):
        self.rows, balance = [], Decimal(rng.randint(10000, 500000)) / 100
        self.balances = {}
        for d in range(-60, days + 1):
            day = str(first_day + dt.timedelta(days=d))
            for _ in range(rng.choice([0, 0, 1, 1, 2, 3])):
                amount = Decimal(rng.choice([-350, -350, -2000, -123456, 99900])) / 100
                balance += amount
                self.rows.append({"date": day, "amount": money(amount), "description": rng.choice(SHOPS), "balance": money(balance)})
                self.balances[day] = money(balance)

    def between(self, first, last):
        return [r for r in self.rows if first <= r["date"] <= last]


# --- What's in a database ---------------------------------------------------------

STATE = """SELECT
 (SELECT coalesce(list(t), []) FROM (SELECT transaction_id AS id, account_id AS account, amount::VARCHAR AS amount,
    description, notes, transaction_date::VARCHAR AS date, posted_date::VARCHAR AS posted, coalesce(tags, []) AS tags,
    deleted_at::VARCHAR AS deleted, parent_transaction_id AS parent, coalesce(lf_id, sf_id) AS lf_id, csv_batch_id AS batch,
    csv_fingerprint AS fingerprint, coalesce(tags_auto_applied, false) AS auto FROM sys_transactions) t)::JSON::VARCHAR,
 (SELECT coalesce(list(a), []) FROM (SELECT account_id AS id, name, nickname, account_type AS type, classification,
    institution_name AS institution, currency, coalesce(is_manual, false) AS manual, coalesce(lf_id, sf_id) AS lf_id FROM sys_accounts) a)::JSON::VARCHAR,
 (SELECT coalesce(list(b), []) FROM (SELECT snapshot_id AS id, account_id AS account, balance::VARCHAR AS balance,
    snapshot_time::VARCHAR AS time, source, created_at::VARCHAR AS created FROM sys_balance_snapshots) b)::JSON::VARCHAR,
 (SELECT coalesce(list(r), []) FROM (SELECT rule_id AS id, name, sql_condition AS condition, tags, enabled
    FROM sys_transactions_rules) r)::JSON::VARCHAR,
 (SELECT coalesce(list(i), []) FROM (SELECT integration_name AS id, integration_settings->'accountSettings' AS accounts
    FROM sys_integrations) i)::JSON::VARCHAR"""
TABLES = ["transactions", "accounts", "balances", "rules", "banks"]
# Read, but not compared: when exactly, and whether a rule did it
LOOSE = {"transactions": {"deleted", "auto", "fingerprint"}, "balances": {"time", "created"}}


def empty():
    return {table: {} for table in TABLES}


def read_state(values):
    state = {}
    for table, rows in zip(TABLES, values):
        state[table] = {row["id"]: row for row in json.loads(rows)}
    for t in state["transactions"].values():
        t["amount"] = money(t["amount"])
    for b in state["balances"].values():
        b["balance"] = money(b["balance"])
    for i in state["banks"].values():
        settings = i["accounts"]
        settings = json.loads(settings) if isinstance(settings, str) else settings
        # Everything off is the same as nothing there
        i["accounts"] = {n: {k: v for k, v in s.items() if v} for n, s in (settings or {}).items() if any(s.values())}
    return state


def content(table, row):
    """What a row says, for comparing. A new row's id isn't known beforehand."""
    skip = LOOSE.get(table, set())
    row = {k: v for k, v in row.items() if k not in skip}
    if table == "transactions":
        row["tags"], row["hidden"] = sorted(row["tags"]), None
    return row


def differences(expected, actual):
    """Lines that say what's different. New rows are expected under an id with a "?"."""
    lines = []
    ids = {}

    def known(value):
        return ids.get(value, value) if isinstance(value, str) else value

    for table in ["accounts", "transactions", "balances", "rules", "banks"]:
        want, got = expected[table], actual[table]
        extra = {i: r for i, r in got.items() if i not in want}
        for i, row in want.items():
            row = {k: known(v) for k, v in row.items()}
            hidden = bool(row.get("deleted"))
            if i.startswith("?"):
                def same(found):
                    a, b = content(table, row), content(table, found)
                    a.pop("id"), b.pop("id")
                    return a == b and hidden == bool(found.get("deleted"))
                match = next((j for j, found in extra.items() if same(found)), None)
                if match is None:
                    lines.append(f"{table}: missing {short(row)}")
                else:
                    ids[i] = match
                    extra.pop(match)
            elif i not in got:
                lines.append(f"{table}: gone {short(row)}")
            else:
                a, b = content(table, row), content(table, got[i])
                if hidden != bool(got[i].get("deleted")):
                    a["hidden"], b["hidden"] = hidden, not hidden
                changed = [f"{k}: {b[k]!r} instead of {a[k]!r}" for k in a if a[k] != b.get(k)]
                if changed:
                    lines.append(f"{table}: {short(row)} has {', '.join(changed)}")
        lines += [f"{table}: unexpected {short(row)}" for row in extra.values()]
    return lines


def short(row):
    keep = {k: v for k, v in row.items() if v not in (None, [], False, "") and k not in ("fingerprint", "posted", "auto")}
    return json.dumps(keep, ensure_ascii=False)


# --- The programs -----------------------------------------------------------------


def is_locked(database):
    with open(database, "rb") as f:
        return bool(f.read(21)[20] & 1)


class Place:
    """A folder with a database in it, and the programs that use it."""

    def __init__(self, family, name, zone, tl):
        self.family, self.name, self.tl_path = family, name, tl
        self.dir = os.path.join(family.dir, name)
        os.mkdir(self.dir)
        self.env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": self.dir, "TREELINE_DIR": self.dir, "TZ": zone,
            "TMPDIR": family.tmp, "TL_KEYCHAIN_SERVICE": "treeline-test", "TREELINE_DISABLE_UPDATE_CHECKS": "1",
        }
        self.env["TL_DB_PASSWORD"] = family.PASSWORD
        self.env["TL_PRETEND_NOW"] = family.clock
        self.books = empty()  # What should be in here
        self.common = None  # What this computer and the hub last had in common
        self.restored = False  # Whether a backup was restored here since then
        self.asked = False  # Whether a question about a conflict is still open
        self.backups = {}  # What was in each backup

    def program(self, args, kill_after=None):
        process = subprocess.Popen(args, env=self.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            out, err = process.communicate(timeout=kill_after or 180)
        except subprocess.TimeoutExpired:
            process.kill()
            process.communicate()
            if kill_after is None:
                raise Wrong(f"{args[1:3]} on the {self.name} didn't finish in 3 minutes")
            return None
        if process.returncode != 0:
            raise Wrong(f"{' '.join(args[1:4])} failed on the {self.name}: {(err or out).strip()[-600:]}")
        return out

    def tl(self, *args, kill_after=None):
        return self.program([self.tl_path, *args], kill_after)

    def app(self, do, kill_after=None, **what):
        out = self.program([self.family.app, json.dumps({"do": do, **what})], kill_after)
        return None if out is None else json.loads(out)

    def look(self):
        return read_state(json.loads(self.tl("query", STATE, "--json"))["rows"][0])

    @property
    def lock(self):
        """What the database is locked with. The same password gives another key each time."""
        if not is_locked(os.path.join(self.dir, "treeline.duckdb")):
            return None
        with open(os.path.join(self.dir, "encryption.json")) as f:
            return f.read()

    base, base_lock = None, None  # The copy of the last sync, and what that's locked with

    def look_at_base(self):
        """Which copy it has now, and whether that has a password."""
        path = os.path.join(self.dir, ".treeline.base.duckdb")
        if not os.path.exists(path):
            return None, False
        with open(path, "rb") as f:
            return hashlib.sha256(f.read()).hexdigest(), is_locked(path)

    def remember_base(self):
        """After syncing with the hub. True if it saved a new copy."""
        now, locked = self.look_at_base()
        new = now != self.base
        if new:
            self.base, self.base_lock = now, self.lock if locked else None
        with open(os.path.join(self.dir, "hub.json")) as f:
            self.restored = json.load(f).get("restored", False)
        return new

    def can_compare(self):
        """After changing the password and restoring a backup from before, it can't open
        that copy anymore. Then there's one question for everything."""
        now, locked = self.look_at_base()
        return now is not None and (not locked or self.base_lock == self.lock)


class Hub(Place):
    """`tl serve`, and an AI that's connected to it."""

    TOKEN = "a-master-token-for-the-household-test"
    port = None  # Picked once: the computers remember where it is

    def start(self):
        env = {**self.env, "TL_HUB_TOKEN": self.TOKEN}
        if not self.port:
            with socket.socket() as s:
                s.bind(("127.0.0.1", 0))
                self.port = s.getsockname()[1]
        self.url = f"http://127.0.0.1:{self.port}"
        log = open(os.path.join(self.family.dir, "hub.log"), "a")
        self.server = subprocess.Popen([self.tl_path, "serve", "--host", "127.0.0.1", "--port", str(self.port)],
                                       env=env, stdout=log, stderr=log)
        for _ in range(300):
            try:
                urllib.request.urlopen(f"{self.url}/health", timeout=5).read()
                return
            except OSError:
                time.sleep(0.1)
        raise Wrong("the hub didn't start")

    def post(self, path, data, token=None):
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        if token:
            headers["Authorization"] = f"Bearer {token}"
        request = urllib.request.Request(self.url + path, json.dumps(data).encode(), headers)
        with urllib.request.urlopen(request, timeout=180) as answer:
            return json.loads(answer.read() or "null")

    def form(self, path, **data):
        class Stay(urllib.request.HTTPRedirectHandler):
            def redirect_request(self, *args):
                return None
        try:
            answer = urllib.request.build_opener(Stay).open(self.url + path, urllib.parse.urlencode(data).encode(), timeout=60)
            return answer.headers, answer.read()
        except urllib.error.HTTPError as e:
            if e.code not in (302, 303):
                raise
            return e.headers, b""

    def sign_in(self):
        import hashlib
        back = "http://localhost/cb"
        client = self.post("/register", {"redirect_uris": [back], "client_name": "AI"})["client_id"]
        verifier = secrets.token_urlsafe(48)
        challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
        headers, _ = self.form("/authorize", hub_token=self.TOKEN, redirect_uri=back, state="s", code_challenge=challenge,
                               code_challenge_method="S256", client_id=client, scope="read write")
        code = urllib.parse.parse_qs(urllib.parse.urlparse(headers["location"]).query)["code"][0]
        _, body = self.form("/token", grant_type="authorization_code", code=code, code_verifier=verifier,
                            redirect_uri=back, client_id=client)
        self.access = json.loads(body)["access_token"]

    @contextlib.contextmanager
    def stopped_after(self, seconds):
        """The power goes off there while a computer is syncing with it."""
        def stop():
            time.sleep(seconds)
            self.server.kill()
            self.server.wait()
            self.start()
        with ThreadPoolExecutor(1) as pool:
            job = pool.submit(stop) if seconds else None
            try:
                yield
            finally:
                if job:
                    job.result()

    def tool(self, name, kill_after=None, **arguments):
        ask = lambda: self.post("/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                                         "params": {"name": name, "arguments": arguments}}, self.access)
        if kill_after is None:
            answer = ask()
        else:  # The power goes off, or it's updated just now.
            with ThreadPoolExecutor(1) as pool:
                job = pool.submit(ask)
                try:
                    answer = job.result(timeout=kill_after)
                except TimeoutError:
                    self.server.kill()
                    self.server.wait()
                    job.exception()
                    self.start()
                    return None
        result = answer.get("result") or {"isError": True, "content": [{"text": json.dumps(answer)}]}
        if result.get("isError"):
            raise Wrong(f"the AI's {name} failed: {result['content'][0]['text'][-600:]}")
        return json.loads(result["content"][0]["text"])

    def look(self):
        return read_state(self.tool("query", sql=STATE)["rows"][0])


# --- Merging, as BEHAVIOR.md describes it -----------------------------------------

BY_HAND = {
    "transactions": ["account", "amount", "description", "notes", "date", "tags"],
    "accounts": ["name", "nickname", "type", "classification", "institution", "currency"],
    "balances": ["account", "balance"],
    "rules": ["name", "condition", "tags", "enabled"],
    "banks": ["accounts"],
}


def merge_modes(base, mine, theirs):
    """Each switch of each bank account is a thing of its own. It's on or it isn't, so if
    both changed it, they changed it to the same."""
    switches = {(n, k) for side in (base, mine, theirs) for n, s in side.items() for k in s}
    result = {}
    for n, k in switches:
        b, m, t = (bool(side.get(n, {}).get(k)) for side in (base, mine, theirs))
        if m if m != b else t:
            result.setdefault(n, {})[k] = True
    return result


def merge(bank, base, mine, theirs, restored, winner=None, files=True):
    """What two computers should have after they come together, and what somebody has
    to decide first. `winner` is "mine" or "theirs". After a backup was `restored`, what
    the bank sent later is only missing. Not every version knows that two
    copies of what was in the same file are one (`files`)."""
    base, mine = copy.deepcopy(base), copy.deepcopy(mine)

    # What both got from the bank is there once. It started as what the bank sent.
    def match(table, original):
        def only_on(side, other):
            return {r["lf_id"]: r for i, r in side[table].items() if r["lf_id"] and i not in other[table]}
        ours, yours = only_on(mine, theirs), only_on(theirs, mine)
        renamed = {ours[n]["id"]: yours[n]["id"] for n in ours.keys() & yours.keys()}
        # If it was there before, then one side removed it and found it again.
        again = [(yours[n]["id"], theirs if ours[n]["id"] in base[table] else mine) for n in ours.keys() & yours.keys()
                 if ours[n]["id"] in base[table] or yours[n]["id"] in base[table]]
        for n in ours.keys() & yours.keys():
            row = mine[table].pop(ours[n]["id"])
            base[table].pop(row["id"], None)
            row["id"] = yours[n]["id"]
            mine[table][row["id"]] = row
            base[table][row["id"]] = original(n, row, yours[n])
        for side in (mine, base):
            for rows, column in [("transactions", "account"), ("transactions", "parent"), ("balances", "account")]:
                for row in side[rows].values():
                    row[column] = renamed.get(row.get(column), row.get(column))
        if table == "transactions":
            matched = set(renamed.values())  # Unless a backup from before they were one was restored
            base[table] = {i: t for i, t in base[table].items() if t["parent"] not in matched or (i in mine[table] and i in theirs[table])}
        return again

    def tags_by_rule(a, b):
        return b["tags"] if b["auto"] and not a["auto"] else a["tags"] if a["auto"] and not b["auto"] else \
            [t for t in b["tags"] if t in a["tags"]]

    def account_from_bank(number, a, b):
        return {**b, "name": bank.accounts[number]["name"], "nickname": None, "type": None,
                "classification": a["classification"] if a["classification"] == b["classification"] else "asset"}

    def transaction_from_bank(number, a, b):
        sent = bank.transactions[number]
        return {**b, "amount": sent["amount"], "description": sent["description"], "date": sent["date"], "notes": None,
                "deleted": None, "tags": tags_by_rule(a, b)}

    def match_files():
        """What both imported from a file is there once. It started as what was in the file."""
        def only_on(side, other):
            found = collections.defaultdict(list)
            for i, t in side["transactions"].items():
                if t["fingerprint"] and not t["lf_id"] and i not in other["transactions"] and i not in base["transactions"]:
                    found[t["fingerprint"]].append(t)
            for same in found.values():  # Those that are most alike go together
                same.sort(key=lambda t: (t["deleted"] is None, chr(31).join(sorted(t["tags"])), t["notes"] or "", t["id"]))
            return found
        ours, yours = only_on(mine, theirs), only_on(theirs, mine)
        for number in ours.keys() & yours.keys():
            original = dict(zip(("date", "amount", "description"), bank.files[number]))
            for a, b in zip(ours[number], yours[number]):
                if any(original[k] not in (a[k], b[k]) for k in original):
                    continue  # Nobody can tell anymore what it was
                old = a["id"]
                mine["transactions"][b["id"]] = {**mine["transactions"].pop(old), "id": b["id"], "batch": b["batch"]}
                for part in mine["transactions"].values():
                    if part["parent"] == old:
                        part["parent"] = b["id"]
                base["transactions"][b["id"]] = {**b, **original, "notes": None, "deleted": None, "tags": tags_by_rule(a, b)}
        days = {(b["account"], b["time"], b["balance"], b["source"]) for i, b in theirs["balances"].items() if i not in base["balances"]}
        mine["balances"] = {i: b for i, b in mine["balances"].items() if i in base["balances"] or i in theirs["balances"] or
                            b["source"] not in ("csv_import", "backfill") or
                            (b["account"], b["time"], b["balance"], b["source"]) not in days}

    found_again = match("accounts", account_from_bank)
    # A sync was cut off after one of them got everything. Then nobody knows what the
    # other accounts were called before one of them changed it.
    for i in (mine["accounts"].keys() & theirs["accounts"].keys()) - base["accounts"].keys():
        a, b = mine["accounts"][i], theirs["accounts"][i]
        before = account_from_bank(b["lf_id"], a, b) if b["lf_id"] else \
            {**b, "name": "", "nickname": None, "type": None, "institution": None, "currency": "",
             "classification": a["classification"] if a["classification"] == b["classification"] else "asset"}
        base["accounts"][i] = {k: b[k] if a[k] == b[k] else before[k] for k in b}
    match("transactions", transaction_from_bank)
    if files:
        match_files()

    def started_over(side, accounts):
        """What the bank sent before that is missing on this side, but nobody deleted it."""
        gone_accounts = {i for i in accounts if i in base["accounts"] and base["accounts"][i]["lf_id"] and i not in side["accounts"]}
        gone = {i for i, t in base["transactions"].items() if t["lf_id"] and t["account"] in accounts and i not in side["transactions"]}
        base["transactions"] = {i: t for i, t in base["transactions"].items()
                                if i not in gone and t["parent"] not in gone and t["account"] not in gone_accounts}
        base["balances"] = {i: b for i, b in base["balances"].items() if b["account"] not in gone_accounts and not (
            b["source"] == "sync" and b["account"] in accounts and i not in side["balances"])}
        base["accounts"] = {i: a for i, a in base["accounts"].items() if i not in gone_accounts}

    if restored:
        started_over(mine, set(base["accounts"]))
    for account, side in found_again:
        started_over(side, {account})

    questions = []
    result = empty()
    tidy = lambda v: sorted(v) if isinstance(v, list) else v
    changed = lambda table, a, b, but=None: any(
        tidy(a[k]) != tidy(b[k]) and (but is None or tidy(but[k]) != tidy(b[k])) for k in BY_HAND[table])

    # A split is one decision: the original and all of its parts.
    def family_of(row):
        return row["parent"] or row["id"]
    with_parts = {t["parent"] for side in (base, mine, theirs) for t in side["transactions"].values() if t["parent"]}
    split_now = set()
    for side in (mine, theirs):
        for i, row in side["transactions"].items():
            if row["parent"] and i not in base["transactions"]:
                split_now.add(row["parent"])

    removed = {}  # Accounts one side removed
    for i in base["accounts"]:
        gone = [name for name, side in (("mine", mine), ("theirs", theirs)) if i not in side["accounts"]]
        if len(gone) == 1:
            removed[i] = gone[0]
    disputed_accounts, disputed_families = set(), set()

    def used_by_hand(table, row, before):
        if before is not None:
            return changed(table, before, row) or bool(row.get("deleted")) != bool(before.get("deleted"))
        if table == "transactions":
            return not row["lf_id"] or bool(row["notes"]) or bool(row["tags"] and not row["auto"])
        return table != "balances" or row["source"] != "sync"

    for table in TABLES:
        for i in {**base[table], **mine[table], **theirs[table]}:
            b, m, t = base[table].get(i), mine[table].get(i), theirs[table].get(i)
            account = (m or t or b).get("account") if table in ("transactions", "balances") else i
            by = removed.get(account)
            if by and table != "rules" and table != "banks":
                still = t if by == "mine" else m
                if still and used_by_hand(table, still, b):
                    questions.append(f"{table}: {by} removed the account of {short(still)}")
                    disputed_accounts.add(account)
                continue
            if b is None or m is None or t is None:
                if b is None:
                    # The hub got it, but its answer was lost. Nobody knows who has the original.
                    if m and t and (content(table, m) != content(table, t) or bool(m.get("deleted")) != bool(t.get("deleted"))
                                    or (i in split_now and m["deleted"] != t["deleted"])):
                        questions.append(f"{table}: both added {i}")
                        disputed_families.add(m.get("parent") or i)
                    result[table][i] = t if m is None or (t and winner == "theirs") else m
                elif m or t:
                    if used_by_hand(table, m or t, b) or (i in split_now and (m or t)["deleted"] != b["deleted"]):
                        questions.append(f"{table}: one side removed {short(b)}, the other changed it")
                        if table == "transactions":
                            disputed_families.add(family_of(b))
                        elif i in {"mine": mine, "theirs": theirs}.get(winner, base)[table]:
                            result[table][i] = m or t
                continue
            row = dict(b)
            for k in t:
                if k in ("deleted", "auto", "fingerprint"):
                    continue
                ours, yours = tidy(m[k]) != tidy(b[k]), tidy(t[k]) != tidy(b[k])
                row[k] = m[k] if ours else t[k]
                if table == "banks" and k == "accounts":
                    row[k] = merge_modes(b[k], m[k], t[k])
                    continue
                if ours and yours and tidy(m[k]) != tidy(t[k]):
                    questions.append(f"{table}: {k} of {short(b)} is {m[k]!r} here and {t[k]!r} on the hub")
                    row[k] = {"mine": m, "theirs": t}.get(winner, b)[k]
            if table == "transactions":
                ours, yours = m["deleted"] != b["deleted"], t["deleted"] != b["deleted"]
                row["deleted"] = m["deleted"] if ours else t["deleted"]
                both = ours and yours
                if (both and (bool(m["deleted"]) != bool(t["deleted"]) or i in split_now) and m["deleted"] != t["deleted"]) \
                        or (ours and not yours and m["deleted"] and changed(table, b, t, but=m)) \
                        or (yours and not ours and t["deleted"] and changed(table, b, m, but=t)):
                    questions.append(f"{table}: {short(b)} is hidden on one side and changed on the other")
                    row["deleted"] = {"mine": m, "theirs": t}.get(winner, b)["deleted"]
                    if family_of(b) in with_parts:
                        disputed_families.add(family_of(b))
            result[table][i] = row

    # Whoever wins, wins everything that belongs together.
    won = {"mine": mine, "theirs": theirs}.get(winner, base)
    for account, by in removed.items():
        if account in disputed_accounts and account in won["accounts"]:
            result["accounts"][account] = won["accounts"][account]
            for table in ("transactions", "balances"):
                for i, row in won[table].items():
                    if row["account"] == account:
                        result[table][i] = row
    for i in {**base["transactions"], **mine["transactions"], **theirs["transactions"]}:
        some = next(s["transactions"][i] for s in (mine, theirs, base) if i in s["transactions"])
        if family_of(some) in disputed_families and some["account"] not in removed:
            if i in won["transactions"] and i in result["transactions"]:
                result["transactions"][i]["deleted"] = won["transactions"][i]["deleted"]
            elif i in won["transactions"]:
                result["transactions"][i] = won["transactions"][i]
            else:
                result["transactions"].pop(i, None)
    return result, questions


# --- The family -------------------------------------------------------------------


class Family:
    PASSWORD = "correct horse"

    def __init__(self, seed, days, tl, app, folder, old=None, currencies=1):
        self.currencies = currencies
        self.seed, self.rng, self.app, self.tl = seed, random.Random(seed), app, tl
        self.dir = os.path.join(folder, f"family-{seed}")
        shutil.rmtree(self.dir, ignore_errors=True)
        self.tmp = os.path.join(self.dir, "tmp")
        os.makedirs(self.tmp)
        self.clock = os.path.join(self.dir, "now")  # A file with the time, for syncing
        self.days, self.diary, self.hub = days, [], None
        # Whether they have one. Not on a Mac: turning it on saves the key in the keychain,
        # and macOS may ask whoever is at this computer whether that's all right.
        self.passwords = sys.platform != "darwin"
        # The seeds of a day start with it, so the same family can be repeated later.
        try:
            self.last_day = min(dt.datetime.strptime(str(seed)[:-3], "%y%m%d").date(), dt.date.today())
        except ValueError:
            self.last_day = dt.date.today()
        first = self.last_day - dt.timedelta(days=days - 1)
        self.bank = Bank(self.rng, first, days, self.rng.choice(["lunchflow", "simplefin"]), currencies)
        self.paper = Paper(self.rng, first, days)
        self.fingerprints = self.bank.files = {}  # What was in the files
        zones = self.rng.sample(["America/Denver", "Pacific/Honolulu", "Asia/Tokyo", "Europe/Berlin", "UTC"], 3)
        self.currency = self.rng.choice(["USD", "USD", "EUR", "BRL"])  # From Settings
        self.hub = Hub(self, "hub", "UTC", old or tl)
        self.laptop, self.desktop = Place(self, "laptop", zones[0], old or tl), Place(self, "desktop", zones[1], old or tl)
        self.computers = [self.laptop, self.desktop]
        for place in self.computers + [self.hub]:
            with open(os.path.join(place.dir, "settings.json"), "w") as f:
                json.dump({"app": {"currency": self.currency}}, f)
            place.old = bool(old)
            # That came in the same version as this option.
            place.knows_files = not old or "--preview" in place.tl("query", "--help")
            # Versions before that made everything dollars.
            place.knows_currencies = not old or "--currency " in place.tl("import", "--help")
            # Until 26.12.3002, every sync saved the balance, also when it was the same.
            place.saves_again = bool(old) and self.release(old) <= (26, 12, 3002)
        self.last_import = None
        self.home = False  # At the end, when nothing gets interrupted anymore

    def release(self, tl):
        said = subprocess.run([tl, "--version"], capture_output=True, text=True).stdout
        number = re.search(r"\b(\d+)\.(\d+)\.(\d+)\b(?!-dev)", said)
        if not number:
            raise Wrong(f"--old needs a `tl` that knows its version, this one says {said.strip()!r}")
        return tuple(map(int, number.groups()))

    def note(self, line):
        self.diary.append(f"{self.bank.today} {line}")

    def check(self, place, expected, what):
        """Compare a place with the books, then go on with what's really there."""
        actual = place.look()
        wrong = differences(expected, actual)
        if wrong:
            ids = {line.split('"lf_id": "')[1].split('"')[0] for line in wrong if '"lf_id": "' in line}
            before = [f"{short(t)} posted {t['posted']}" for t in place.books["transactions"].values() if t["lf_id"] in ids]
            raise Wrong(f"after {what} on the {place.name}:\n  " + "\n  ".join(wrong[:25])
                        + "\n  what was there before of these:\n  " + "\n  ".join(before[:25] or ["nothing"])
                        + f"\n  the banks: {json.dumps(place.books['banks'])}")
        self.always_true(place, actual)
        place.books = actual

    def always_true(self, place, state):
        ids = collections.Counter(t["lf_id"] for t in state["transactions"].values() if t["lf_id"])
        twice = [i for i, n in ids.items() if n > 1]
        if twice:
            raise Wrong(f"the {place.name} has {len(twice)} bank transactions twice: {twice[:5]}")
        numbers = collections.Counter(a["lf_id"] for a in state["accounts"].values() if a["lf_id"])
        if any(n > 1 for n in numbers.values()):
            raise Wrong(f"the {place.name} has a bank account twice")
        lost = [short(t) for t in state["transactions"].values() if t["account"] not in state["accounts"]]
        lost += [short(t) for t in state["transactions"].values()
                 if t["parent"] and not t["deleted"] and t["parent"] not in state["transactions"]]
        if lost:
            raise Wrong(f"the {place.name} has rows that belong to nothing: {lost[:5]}")

    def do(self, place, what, act, expected, whole=True):
        """Do something and compare. Now and then the program is killed halfway: then
        everything has to be as it was, or as it should have become."""
        killed = self.rng.random() < 0.06 and not self.home
        after = self.rng.uniform(0.02, 0.4) * (4 if place.lock else 1) if killed else None
        self.note(f"{place.name}: {what}" + (" (interrupted)" if killed else ""))
        out = act(after)
        if out is not None or not killed:
            self.check(place, expected(out), what)
            return out
        actual = place.look()
        nothing = differences(place.books, actual)
        done = differences(expected(None), actual)
        if nothing and done and whole:
            raise Wrong(f"{what} on the {place.name} was interrupted and left half of it:\n  compared with before:\n  "
                        + "\n  ".join(nothing[:10]) + "\n  compared with after:\n  " + "\n  ".join(done[:10]))
        self.always_true(place, actual)
        place.books = actual
        self.diary[-1] += " → nothing happened" if not nothing else " → it was done"
        return None

    # -- What can happen --

    def visible(self, place, only=lambda t: True):
        rows = place.books["transactions"].values()
        return self.in_order(t for t in rows if not t["deleted"] and only(t))

    @staticmethod
    def in_order(rows):
        """By what they say. Their ids are different every time."""
        chance = {"id", "account", "parent", "batch", "fingerprint", "deleted", "time", "created"}
        return sorted(rows, key=lambda row: json.dumps({k: v for k, v in row.items() if k not in chance}, sort_keys=True))

    def by_rules(self, state, row):
        row = {**row, "tags": list(row["tags"])}
        for rule in state["rules"].values():
            if rule["enabled"] and CONDITIONS[rule["condition"]](row):
                new = [t for t in rule["tags"] if t not in row["tags"]]
                row["tags"] += new
                row["auto"] = row["auto"] or bool(new)
        return row

    def new_row(self, account, amount, description, day, **more):
        return {"id": "?", "account": account, "amount": money(amount), "description": description, "notes": None,
                "date": str(day), "posted": str(day), "tags": [], "deleted": None, "parent": None, "lf_id": None,
                "batch": None, "fingerprint": None, "auto": False, **more}

    def says_nothing_new(self, state, account, number):
        """SimpleFIN says from when a balance is. The same one again isn't saved twice, unless
        there's another one from that moment by now. Lunch Flow only knows it from now."""
        if self.bank.provider != "simplefin":
            return False
        same_moment = [b for b in state["balances"].values()
                       if b["account"] == account and b["time"] == f"{self.bank.known_until(number)} 12:00:00"]
        last = max(same_moment, key=lambda b: b["created"], default=None)
        return last is not None and last["balance"] == self.bank.balance(number)

    def after_bank_sync(self, state, knows_currencies=True, saves_again=False):
        state = copy.deepcopy(state)
        modes = state["banks"][self.bank.provider]["accounts"]
        numbers = {a["lf_id"]: i for i, a in state["accounts"].items() if a["lf_id"]}
        there = {t["lf_id"] for t in state["transactions"].values()}
        for number, account in self.bank.accounts.items():
            mode = modes.get(number, {})
            if mode.get("disabled"):
                continue
            if number not in numbers:
                numbers[number] = f"?{number}"
                state["accounts"][f"?{number}"] = {
                    "id": f"?{number}", "name": account["name"], "nickname": None, "type": None, "classification": "asset",
                    "institution": "First Bank", "currency": self.bank.known_currency(number), "manual": False, "lf_id": number}
            else:
                before = state["accounts"][numbers[number]]
                # Older versions made it dollars when the bank didn't say.
                before.update(name=account["name"], institution="First Bank",
                              currency=self.bank.known_currency(number, before["currency"] if knows_currencies else "USD"))
            if self.bank.is_down(number) and self.bank.provider == "lunchflow":
                continue
            if saves_again or not self.says_nothing_new(state, numbers[number], number):
                state["balances"][f"?{number}"] = {"id": f"?{number}", "account": numbers[number], "source": "sync",
                                                   "balance": self.bank.balance(number), "time": "?"}
            if mode.get("balancesOnly"):
                continue
            for i, t in self.bank.settled(number).items():
                if i not in there:
                    row = self.new_row(numbers[number], t["amount"], t["description"], t["date"], lf_id=i)
                    state["transactions"][f"?{i}"] = self.by_rules(state, {**row, "id": f"?{i}"})
        return state

    def bank_sync(self, place):
        if self.bank.provider not in place.books["banks"]:
            return
        expected = self.after_bank_sync(place.books, place.knows_currencies, place.saves_again)
        # An account that's new while its bank has a problem: if this sync is stopped before it
        # has the transactions, SimpleFIN is only asked for them once the bank works again.
        there = {a["lf_id"] for a in place.books["accounts"].values()}
        waits = self.bank.provider == "simplefin" and any(self.bank.is_down(n) and n not in there for n in self.bank.accounts)
        sync = (lambda k: place.tool("sync", None if waits else k)) if place is self.hub else (
            lambda k: place.tl("sync", "--json", kill_after=None if waits else k))
        # Interrupted, it may have part of it. The next sync gets the rest.
        said = self.do(place, "syncs with the bank", sync, lambda _: expected, whole=False)
        said = json.loads(said) if isinstance(said, str) else said
        if said and not any(map(self.bank.is_down, self.bank.accounts)):
            for result in said["results"]:
                if result["provider_warnings"]:
                    raise Wrong(f"syncing with a bank that's fine on the {place.name} gave {result['provider_warnings']}")
        latest = self.latest_balances(place.books)
        for i, a in place.books["accounts"].items():
            mode = place.books["banks"][self.bank.provider]["accounts"].get(a["lf_id"], {})
            if a["lf_id"] and not self.bank.is_down(a["lf_id"]) and not mode.get("disabled") and "interrupted" not in self.diary[-1]:
                if latest[i]["balance"] != self.bank.balance(a["lf_id"]) and latest[i]["source"] == "sync":
                    raise Wrong(f"{a['name']} has {latest[i]['balance']} on the {place.name}, the bank says {self.bank.balance(a['lf_id'])}")

    @staticmethod
    def latest_balances(state):
        latest = {}
        for b in sorted(state["balances"].values(), key=lambda b: b["time"]):
            latest[b["account"]] = b
        return latest

    def edit(self, place):
        rows = self.visible(place)
        if not rows:
            return
        t = self.rng.choice(rows)
        fields = {k: t[k] for k in ("description", "notes", "amount", "tags")} | {"transaction_date": t["date"]}
        what = self.rng.choice(["description", "notes", "amount", "tags", "transaction_date"])
        fields[what] = {"description": f"Edited {self.rng.randint(0, 99)}", "notes": f"It's note {self.rng.randint(0, 99)}",
                        "amount": money(Decimal(t["amount"]) - 1), "tags": self.rng.sample(TAGS, 2),
                        "transaction_date": str(dt.date.fromisoformat(t["date"]) - dt.timedelta(days=1))}[what]
        after = copy.deepcopy(place.books)
        after["transactions"][t["id"]].update({("date" if k == "transaction_date" else k): v for k, v in fields.items()})
        self.do(place, f"changes the {what} of {t['description']!r} ({t['id'][:8]}) to {fields[what]!r}",
                lambda k: self.click(place, "edit_transaction", k, id=t["id"], fields=fields), lambda _: after)

    def tag(self, place):
        rows = self.visible(place)
        if not rows:
            return
        some = self.rng.sample(rows, min(len(rows), self.rng.randint(1, 3)))
        new, replace = self.rng.choice(TAGS[:2] + TAGS[3:]), self.rng.random() < 0.3
        after = copy.deepcopy(place.books)
        for t in some:
            tags = after["transactions"][t["id"]]["tags"]
            after["transactions"][t["id"]]["tags"] = [new] if replace else tags + [new] * (new not in tags)
        ids = ",".join(t["id"] for t in some)
        what = f"tags {[t['id'][:8] for t in some]} with {new!r}" + (" instead" if replace else "")
        more = ["--replace"] if replace else []
        tag = (lambda k: place.tool("tag", k, tags=new, transaction_ids=ids.split(","), replace=replace)) if place is self.hub \
            else (lambda k: place.tl("tag", new, "--ids", ids, *more, kill_after=k))
        self.do(place, what, tag, lambda _: after)

    def delete(self, place):
        rows = self.visible(place, lambda t: not t["parent"])
        if not rows:
            return
        t = self.rng.choice(rows)
        after = copy.deepcopy(place.books)
        after["transactions"][t["id"]]["deleted"] = "now"
        self.do(place, f"deletes {t['description']!r} ({t['id'][:8]})", lambda k: self.click(place, "delete", k, ids=[t["id"]]), lambda _: after)

    @staticmethod
    def click(place, do, kill_after, **what):
        """Something in the app that has no answer, so it can be told from being killed."""
        out = place.program([place.family.app, json.dumps({"do": do, **what})], kill_after)
        return None if out is None else out or "done"

    def split(self, place):
        rows = self.visible(place, lambda t: not t["parent"] and abs(Decimal(t["amount"])) > 5)
        if not rows:
            return
        t = self.rng.choice(rows)
        first = money(Decimal(t["amount"]) / 3)
        parts = [{"description": "First part", "amount": first}, {"description": None, "amount": money(Decimal(t["amount"]) - Decimal(first))}]
        after = copy.deepcopy(place.books)
        after["transactions"][t["id"]]["deleted"] = "now"
        for n, part in enumerate(parts):
            row = self.new_row(t["account"], part["amount"], part["description"], t["date"], parent=t["id"], tags=list(t["tags"]))
            after["transactions"][f"?{n}"] = {**row, "id": f"?{n}"}
        self.do(place, f"splits {t['description']!r} ({t['id'][:8]})", lambda k: self.click(place, "split", k, id=t["id"], parts=parts), lambda _: after)

    def unsplit(self, place):
        parts = self.visible(place, lambda t: t["parent"])
        if not parts:
            return
        parent = self.rng.choice(parts)["parent"]
        after = copy.deepcopy(place.books)
        after["transactions"][parent]["deleted"] = None
        for t in after["transactions"].values():
            if t["parent"] == parent:
                t["deleted"] = "now"
        self.do(place, f"undoes the split of {parent[:8]}", lambda k: self.click(place, "unsplit", k, id=parent), lambda _: after)

    def add_transaction(self, place):
        accounts = [a["id"] for a in self.in_order(place.books["accounts"].values())]
        if not accounts:
            return
        account, day = self.rng.choice(accounts), self.bank.today - dt.timedelta(days=self.rng.randint(0, 9))
        # Rent that's due next month
        if self.rng.random() < 0.15:
            day = self.bank.today + dt.timedelta(days=self.rng.randint(5, 30))
        amount = money(Decimal(self.rng.randint(-9999, 9999)) / 100)
        after = copy.deepcopy(place.books)
        after["transactions"]["?"] = self.new_row(account, amount, "Typed in", day, tags=["work"])
        fields = {"description": "Typed in", "amount": amount, "transaction_date": str(day), "tags": ["work"]}
        self.do(place, f"adds a transaction of {amount} on {day}",
                lambda k: self.click(place, "add_transaction", k, account=account, fields=fields), lambda _: after)

    def account(self, place):
        accounts = [a["id"] for a in self.in_order(place.books["accounts"].values())]
        after = copy.deepcopy(place.books)
        what = self.rng.choice(["add", "nickname", "type", "remove", "mode"])
        if what == "add" or not accounts:
            liability, balance = self.rng.random() < 0.4, money(Decimal(self.rng.randint(1, 99999)) / 100)
            name = f"Account {self.rng.randint(0, 999)}"
            kind = "liability" if liability else "asset"
            fields = {"name": f" {name} ", "nickname": "", "account_type": "loan" if liability else "cash", "classification": kind}
            currency = self.rng.choice(CURRENCIES + [None])  # None: the one from Settings
            if currency:
                fields["currency"] = currency.lower()
            after["accounts"]["?"] = {"id": "?", "name": name, "nickname": None, "type": fields["account_type"], "classification": kind,
                                      "institution": None, "currency": currency or self.currency, "manual": True, "lf_id": None}
            after["balances"]["?b"] = {"id": "?b", "account": "?", "balance": money(-Decimal(balance) if liability else balance),
                                       "source": "manual", "time": "?"}
            self.do(place, f"adds {name}, a {kind} with {balance} {currency or 'in the usual currency'}", lambda k: self.click(
                place, "add_account", k, fields=fields, currency=self.currency, balance=balance, day=str(self.bank.today)), lambda _: after)
            return
        a = place.books["accounts"][self.rng.choice(accounts)]
        if what in ("nickname", "type"):
            a = {**a, what: f"Nick {self.rng.randint(0, 9)}" if what == "nickname" else self.rng.choice(["checking", "savings", "cash"])}
            fields = {"name": a["name"], "nickname": a["nickname"], "institution_name": a["institution"],
                      "account_type": a["type"], "classification": a["classification"]}
            after["accounts"][a["id"]] = a
            self.do(place, f"changes the {what} of {a['name']} to {a[what]!r}",
                    lambda k: self.click(place, "edit_account", k, id=a["id"], fields=fields), lambda _: after)
        elif what == "remove" and self.rng.random() < 0.4:
            after["accounts"].pop(a["id"])
            for table in ("transactions", "balances"):
                after[table] = {i: r for i, r in after[table].items() if r["account"] != a["id"]}
            # That's a few steps, because DuckDB can't do it in one. Stopped halfway, the account
            # is still there. A sync brings all of it back, and removing it again gets the rest.
            remove = lambda k: self.click(place, "remove_account", k, id=a["id"])
            self.do(place, f"removes {a['name']}", remove, lambda _: after, whole=False)
            if a["id"] in place.books["accounts"] and "it was done" in self.diary[-1]:
                self.bank_sync(place)
                self.note(f"{place.name}: removes {a['name']} again")
                remove(None)
                after = copy.deepcopy(place.books)
                after["accounts"].pop(a["id"])
                for table in ("transactions", "balances"):
                    after[table] = {i: r for i, r in after[table].items() if r["account"] != a["id"]}
                self.check(place, after, "removing it again")
        elif what == "mode" and self.bank.provider in place.books["banks"]:
            number, mode = self.rng.choice(sorted(self.bank.accounts)), self.rng.choice(["full", "full", "balances_only", "disabled"])
            modes = after["banks"][self.bank.provider]["accounts"]
            modes.pop(number, None)
            if mode != "full":
                modes[number] = {"balancesOnly": True} if mode == "balances_only" else {"disabled": True}
            self.do(place, f"sets {self.bank.accounts[number]['name']} to {mode}",
                    lambda k: self.click(place, "account_mode", k, bank=self.bank.provider, account=number, mode=mode), lambda _: after)

    def change_currency(self, place):
        accounts = self.in_order(place.books["accounts"].values())
        if not accounts:
            return
        a, new = self.rng.choice(accounts), self.rng.choice(CURRENCIES)
        fields = {"name": a["name"], "nickname": a["nickname"], "institution_name": a["institution"],
                  "account_type": a["type"], "classification": a["classification"], "currency": new}
        if a["lf_id"] and new != a["currency"]:
            self.note(f"{place.name}: tries to change the currency of {a['name']} to {new}, but the bank decides")
            try:
                self.click(place, "edit_account", None, id=a["id"], fields=fields)
            except Wrong as e:
                if "The bank says which currency" not in str(e):
                    raise
            else:
                raise Wrong(f"{a['name']} on the {place.name} got another currency than the bank says")
            self.check(place, place.books, "trying to change a bank's currency")
            return
        after = copy.deepcopy(place.books)
        after["accounts"][a["id"]]["currency"] = new
        self.do(place, f"changes the currency of {a['name']} from {a['currency']} to {new}",
                lambda k: self.click(place, "edit_account", k, id=a["id"], fields=fields), lambda _: after)

    def balance(self, place):
        accounts = [a["id"] for a in self.in_order(place.books["accounts"].values())]
        if not accounts:
            return
        a, after = place.books["accounts"][self.rng.choice(accounts)], copy.deepcopy(place.books)
        mine = [b["id"] for b in self.in_order(b for b in place.books["balances"].values() if b["account"] == a["id"])]
        if mine and self.rng.random() < 0.2:
            one = self.rng.choice(mine)
            after["balances"].pop(one)
            self.do(place, f"deletes a balance of {a['name']}", lambda k: self.click(place, "delete_balance", k, id=one), lambda _: after)
            return
        typed, day = money(Decimal(self.rng.randint(1, 500000)) / 100), self.bank.today - dt.timedelta(days=self.rng.choice([0, 0, 3]))
        stored = money(-Decimal(typed)) if a["classification"] == "liability" else typed
        after["balances"]["?"] = {"id": "?", "account": a["id"], "balance": stored, "source": "manual", "time": "?"}
        self.do(place, f"types a balance of {typed} for {a['name']} on {day}",
                lambda k: self.click(place, "add_balance", k, account=a["id"], balance=typed, day=str(day)), lambda _: after)

    def rule(self, place):
        after, rules = copy.deepcopy(place.books), sorted(place.books["rules"])
        what = self.rng.choice(["save", "save", "delete", "apply"])
        condition, tags = self.rng.choice(list(CONDITIONS)), [self.rng.choice(TAGS)]
        if what == "delete" and rules:
            one = self.rng.choice(rules)
            after["rules"].pop(one)
            self.do(place, "deletes a rule", lambda k: self.click(place, "delete_rule", k, id=one), lambda _: after)
        elif what == "apply":
            for t in after["transactions"].values():
                if not t["deleted"] and CONDITIONS[condition](t):
                    t["tags"] = t["tags"] + [x for x in tags if x not in t["tags"]]
            self.do(place, f"tags everything where {condition} with {tags}",
                    lambda k: self.click(place, "tag_matching", k, condition=condition, tags=tags), lambda _: after)
        else:
            i = self.rng.choice(rules) if rules and self.rng.random() < 0.5 else f"rule-{self.rng.randint(0, 10**9)}"
            rule = {"id": i, "name": f"Rule {self.rng.randint(0, 99)}", "tags": tags, "enabled": self.rng.random() < 0.8}
            after["rules"][i] = {**rule, "condition": condition}
            self.do(place, f"saves a rule: {tags} where {condition}",
                    lambda k: self.click(place, "save_rule", k, rule={**rule, "sql_condition": condition}), lambda _: after)

    def import_file(self, place):
        last = self.bank.today - dt.timedelta(days=self.rng.randint(0, 3))
        first = last - dt.timedelta(days=self.rng.choice([5, 14, 40]))
        rows = self.paper.between(str(first), str(last))
        if not rows:
            return
        days = [r["date"] for r in rows]
        european, balances = self.rng.random() < 0.4, self.rng.random() < 0.7
        path = os.path.join(place.dir, "statement.csv")
        with open(path, "w", newline="") as f:
            import csv
            out = csv.writer(f, delimiter=";" if european else ",")
            comma = (lambda n: n.replace(".", ",")) if european else (lambda n: n)
            out.writerow(["Date", "Description", "Amount"] + ["Balance"] * balances)
            for r in reversed(rows) if self.rng.random() < 0.5 else rows:
                y, m, d = r["date"].split("-")
                out.writerow([f"{d}.{m}.{y}" if european else r["date"], r["description"], comma(r["amount"])] + [comma(r["balance"])] * balances)
        # Each computer can have made one before they came together.
        account = min((i for i, a in place.books["accounts"].items() if a["name"] == "Paper"), default="?a")

        def expected(out):
            after = copy.deepcopy(place.books)
            if account == "?a":
                after["accounts"]["?a"] = {"id": "?a", "name": "Paper", "nickname": None, "type": None, "classification": "asset",
                                           "institution": None, "manual": True, "lf_id": None,
                                           # Older versions didn't look at Settings.
                                           "currency": self.currency if place.knows_currencies else "USD"}
            there = collections.Counter(self.fingerprints.get(t["fingerprint"]) for t in after["transactions"].values()
                                        if t["fingerprint"] and t["account"] == account)
            batch = json.loads(out)["batch_id"] if out else "?"
            for n, r in enumerate(rows):
                key = (r["date"], r["amount"], r["description"])
                if there[key]:
                    there[key] -= 1
                    continue
                row = self.new_row(account, r["amount"], r["description"], r["date"], batch=batch)
                after["transactions"][f"?{n}"] = self.by_rules(after, {**row, "id": f"?{n}"})
            return after

        command = ["import", path, "--account", "Paper" if account == "?a" else account, "--create-if-not-exists", "--json"]
        command += ["--number-format", "eu"] * european + (["--balance-column", "Balance"] if balances else ["--keep-balances"])
        what = f"imports {len(rows)} rows from {days[0]} to {days[-1]}" + " with balances" * balances + ", European" * european
        # An account that's made for the file stays when it's interrupted. Balances are looked at below.
        self.note(f"{place.name}: {what}")
        out = place.tl(*command)
        after, actual = expected(out), place.look()
        account = next((i for i, a in actual["accounts"].items() if a["name"] == "Paper"), None) if account == "?a" else account
        ours = lambda b: b["account"] == account
        after["balances"] = {i: b for i, b in after["balances"].items() if not ours(b)}
        others = {**actual, "balances": {i: b for i, b in actual["balances"].items() if not ours(b)}}
        wrong = differences(after, others)
        before = {i: b for i, b in place.books["balances"].items() if ours(b)}
        now = {i: b for i, b in actual["balances"].items() if ours(b)}
        outside = lambda all_: {i: (b["balance"], b["time"]) for i, b in all_.items() if not balances or not days[0] <= b["time"][:10] <= days[-1]}
        if outside(before) != outside(now):
            wrong.append(f"balances outside of the file changed: {outside(before)} {outside(now)}")
        if balances:
            by_day = collections.defaultdict(list)
            for b in sorted(now.values(), key=lambda b: b["time"]):
                by_day[b["time"][:10]].append(b["balance"])
            # With more of a day from other files, that day's balance isn't touched. That's
            # also so if both computers imported the same before they came together.
            there = collections.Counter(t["posted"] for t in actual["transactions"].values() if t["fingerprint"] and ours(t))
            for day in sorted(d for d in set(days) if there[d] <= days.count(d)):
                if by_day[day][-1:] != [self.paper.balances[day]]:
                    wrong.append(f"{day} ends on {by_day[day]}, the file says {self.paper.balances[day]}")
        if wrong:
            raise Wrong(f"after it {what} on the {place.name}:\n  " + "\n  ".join(wrong[:25]))
        for i, t in actual["transactions"].items():
            if t["fingerprint"] and i not in place.books["transactions"]:
                self.fingerprints[t["fingerprint"]] = (t["date"], t["amount"], t["description"])
        previous, place.books = place.books, actual
        if self.rng.random() < 0.25:
            undo = json.loads(out)["undo"]
            back = copy.deepcopy(actual)
            back["transactions"] = {i: t for i, t in back["transactions"].items() if t["batch"] != undo["batch_id"]}
            back["balances"] = previous["balances"]
            self.do(place, "undoes the import", lambda k: self.click(place, "undo_import", k, undo=undo), lambda _: back)

    def recalculate(self, place):
        accounts = [a["id"] for a in self.in_order(place.books["accounts"].values()) if a["name"] == "Paper" or a["manual"]]
        if not accounts:
            return
        a = place.books["accounts"][self.rng.choice(accounts)]
        typed, known = Decimal(self.rng.randint(1, 500000)) / 100, str(self.bank.today)
        after = copy.deepcopy(place.books)
        changes = collections.defaultdict(Decimal)
        for t in after["transactions"].values():
            if t["account"] == a["id"] and not t["deleted"]:
                changes[t["date"]] += Decimal(t["amount"])
        for b in after["balances"].values():
            if b["account"] == a["id"]:
                changes[b["time"][:10]] += 0
        days = sorted(d for d in changes if d <= known)
        if days:
            after["balances"] = {i: b for i, b in after["balances"].items()
                                 if b["account"] != a["id"] or not days[0] <= b["time"][:10] <= days[-1]}
        value = -typed if a["classification"] == "liability" else typed
        for day in reversed(days):
            after["balances"][f"?{day}"] = {"id": f"?{day}", "account": a["id"], "balance": money(value), "source": "backfill", "time": "?"}
            value -= changes[day]
        self.do(place, f"recalculates {a['name']} from {typed} on {known}", lambda k: self.click(
            place, "recalculate", k, account=a["id"], balance=str(typed), day=known), lambda _: after)

    def knows_about_restoring(self, place, restored):
        """If the next sync doesn't know, it deletes what isn't in the backup on the hub too."""
        path = os.path.join(place.dir, "hub.json")
        if not os.path.exists(path):
            return place.restored or restored
        with open(path, "rb") as f:
            knows = json.load(f).get("restored", False)
        if restored and not knows and not place.old:
            raise Wrong(f"The {place.name} doesn't know that a backup was restored")
        return knows

    def backup(self, place):
        if place.backups and self.rng.random() < 0.35:
            name = self.rng.choice(sorted(place.backups))
            books = place.backups[name]
            self.do(place, f"restores {name}", lambda k: place.tl("backup", "restore", name, "--force", "--json", kill_after=k), lambda _: books)
            place.restored = self.knows_about_restoring(place, "nothing happened" not in self.diary[-1])
        else:
            self.note(f"{place.name}: makes a backup")
            before = set(os.listdir(os.path.join(place.dir, "backups"))) if os.path.isdir(os.path.join(place.dir, "backups")) else set()
            place.tl("backup", "create", "--json")
            for name in set(os.listdir(os.path.join(place.dir, "backups"))) - before:
                place.backups[name] = place.books
        there = os.listdir(os.path.join(place.dir, "backups"))
        place.backups = {n: s for n, s in place.backups.items() if n in there}

    def compact(self, place):
        self.do(place, "compacts", lambda k: place.tl("compact", kill_after=k), lambda _: place.books)

    def at_once(self, place):
        """The app and `tl` do something at the same moment."""
        accounts = [a["id"] for a in self.in_order(place.books["accounts"].values())]
        rows = self.visible(place)
        if not accounts or not rows or self.bank.provider not in place.books["banks"]:
            return
        t, account = self.rng.choice(rows), self.rng.choice(accounts)
        after = copy.deepcopy(place.books)
        after["transactions"][t["id"]]["tags"] = ["both"]
        after["transactions"]["?hand"] = {**self.new_row(account, -5, "At once", self.bank.today), "id": "?hand"}
        after = self.after_bank_sync(after)
        fields = {"description": "At once", "amount": "-5.00", "transaction_date": str(self.bank.today)}
        self.note(f"{place.name}: syncs with the bank, tags {t['id'][:8]} and adds a transaction, all at once")
        with ThreadPoolExecutor(3) as pool:
            jobs = [pool.submit(place.tl, "sync", "--json"), pool.submit(place.tl, "tag", "both", "--ids", t["id"], "--replace"),
                    pool.submit(self.click, place, "add_transaction", None, account=account, fields=fields)]
            for job in jobs:
                job.result()
        self.check(place, after, "doing three things at once")

    def new_day(self, day):
        self.bank.today = day
        with open(self.clock + ".new", "w") as f:
            f.write(f"{day}T18:00:00Z")
        os.replace(self.clock + ".new", self.clock)

    def change_password(self, place):
        """Turn it on or off."""
        what = "decrypt" if place.lock else "encrypt"
        self.note(f"{place.name}: {what}s")
        _, was_locked = place.look_at_base()
        # Without a terminal, this is how to say that you're sure.
        place.env["TREELINE_PASSWORD"] = self.PASSWORD
        place.tl(what, "--json")
        del place.env["TREELINE_PASSWORD"]
        # That goes along, if it could be opened. It's still the same copy.
        place.base, locked = place.look_at_base()
        if locked != was_locked:
            place.base_lock = place.lock if locked else None
        self.check(place, place.books, f"{what}ing")

    # -- The hub --

    def link(self, place):
        self.note(f"{place.name}: links to the hub")
        process = subprocess.Popen([place.tl_path, "hub", "link", "--url", self.hub.url, "--name", place.name],
                                   env=place.env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
        said = []
        for line in process.stderr:
            said.append(line)
            if "user_code=" in line:
                self.hub.form("/authorize", user_code=line.split("user_code=")[1].strip(), hub_token=Hub.TOKEN, client_name=place.name)
        if process.wait(60) != 0:
            raise Wrong(f"linking the {place.name} failed: {''.join(said)[-500:]}")

    def hub_sync(self, place):
        """What the app does all the time: send what changed, get what others changed."""
        hub, books = self.hub, place.books
        if place.common is None:
            if place is self.laptop:
                self.note(f"{place.name}: first push")
                place.tl("hub", "push", "--json")
                self.check(hub, books, "the first push")
            else:
                self.note(f"{place.name}: first pull")
                place.tl("hub", "pull", "--json")
            place.common = hub.books
            self.check(place, hub.books, "the first sync with the hub")
            place.remember_base()
            return
        clean = not differences(place.common, books) and place.common is books
        if clean and self.rng.random() < 0.7:
            self.do(place, "gets the hub's data", lambda k: place.tl("hub", "pull", "--json", kill_after=k), lambda _: hub.books)
            if "nothing happened" not in self.diary[-1]:
                place.books = hub.books
            # Interrupted, it can have the data, but not yet the copy to compare with next time.
            if place.remember_base() or "interrupted" not in self.diary[-1]:
                place.common = hub.books
            return
        merged, questions = merge(self.bank, place.common, books, hub.books, place.restored, files=place.knows_files)
        if self.only_changed_here(place):
            merged, questions = books, []
        self.note(f"{place.name}: syncs with the hub" + (f", {len(questions)} questions" if questions else ""))
        kill_after = self.rng.uniform(0.05, 1.2) if self.rng.random() < 0.1 * self.cut_offs and not self.home else None
        hub_stops = self.rng.uniform(0.05, 1.5) if self.rng.random() < 0.1 * self.cut_offs and not (self.home or kill_after) else None
        try:
            with hub.stopped_after(hub_stops):
                said = place.tl("hub", "push", "--json", kill_after=kill_after)
        except Wrong as e:
            if hub_stops and "a password this device doesn't have" not in str(e):
                self.diary[-1] += " (the hub was stopped)"
                self.interrupted_sync(place, merged if not questions else books)
                return
            self.locked_out(place, e)
            return
        if said is None:
            self.interrupted_sync(place, merged if not questions else books)
            return
        answer = json.loads(said)
        said = answer["status"]
        if said == "cant_merge":
            raise Wrong(f"the {place.name} couldn't merge: {answer['reason']}")
        if said == "no_base_snapshot" and not place.can_compare():
            self.diary[-1] += " → can't compare, takes the hub's data"
            self.start_over(place)
            return
        if (said == "conflict") != bool(questions):
            raise Wrong(f"the {place.name} " + (f"wasn't asked ({said}), although {questions[:5]}" if questions else
                        "was asked, although nobody changed the same thing twice:\n  " + place.tl("hub", "conflicts", "--json")[-3000:]))
        if questions:
            self.check(place, books, "being asked about a conflict")
            self.check(hub, hub.books, "the other side being asked about a conflict")
            place.asked = True
            if self.rng.random() < 0.6:
                self.decide(place)
            return
        place.asked = False
        self.together(place, merged, "coming together")

    def only_changed_here(self, place):
        """Then the hub takes it as it is. That's the same as merging, except for an account
        that was removed and that the bank sent again: it's a new one."""
        with open(os.path.join(place.dir, "hub.json")) as f:
            before = json.load(f).get("baseHash")
        with open(os.path.join(self.hub.dir, "hub-sync.json")) as f:
            same = json.load(f)["current_hash"] == before
        return same and not place.restored and not differences(place.common, self.hub.books)

    def locked_out(self, place, error):
        """The hub's data has a password that this computer doesn't know. It says so, and
        starts over from the hub's data."""
        if "a password this device doesn't have" not in str(error) or self.hub.lock in (None, place.lock):
            raise error
        self.diary[-1] += " → locked out, takes the hub's data"
        self.start_over(place)

    def start_over(self, place):
        self.check(place, place.books, "not being able to sync")
        self.check(self.hub, self.hub.books, "somebody not being able to sync")
        # Not by accident: what the hub hasn't got would be gone.
        would_lose = place.common is not None and differences(place.common, place.books) and differences(self.hub.books, place.books)
        try:
            place.tl("hub", "pull", "--json")
            if would_lose:
                raise Wrong("pulling replaced changes that the hub hasn't got:\n  " + "\n  ".join(would_lose[:5]))
        except Wrong as e:
            if "unsynced_changes" not in str(e):
                raise
            self.check(place, place.books, "pulling with changes that the hub hasn't got")
            place.tl("hub", "pull", "--force", "--json")
        self.check(place, self.hub.books, "starting over from the hub's data")
        place.common, place.restored, place.asked = self.hub.books, False, False
        place.books = self.hub.books
        place.remember_base()

    def interrupted_sync(self, place, merged):
        """Each side has what it had, or everything. The next sync does the rest."""
        self.diary[-1] += " (interrupted)"
        # Once the merged data is here, both have in common what the hub had. Once the
        # hub said that it got it too, it's all of it.
        with open(os.path.join(place.dir, "treeline.duckdb"), "rb") as f:
            hub_got_it = place.look_at_base()[0] == hashlib.sha256(f.read()).hexdigest()
        hub_had = self.hub.books
        for side, before in ((place, place.books), (self.hub, self.hub.books)):
            actual = side.look()
            wrong = [differences(expected, actual) for expected in (before, merged)]
            if all(wrong):
                raise Wrong(f"an interrupted sync left half of it on the {side.name}:\n  compared with before:\n  "
                            + "\n  ".join(wrong[0][:10]) + "\n  compared with after:\n  " + "\n  ".join(wrong[1][:10]))
            self.always_true(side, actual)
            side.books = actual
        if place.remember_base():
            place.common = self.hub.books if hub_got_it else hub_had

    def decide(self, place):
        winner = self.rng.choice(["local", "hub"])
        merged, questions = merge(self.bank, place.common, place.books, self.hub.books, place.restored,
                                  "mine" if winner == "local" else "theirs", place.knows_files)
        self.note(f"{place.name}: decides for {winner}: {questions[:3]}")
        try:
            place.tl("hub", "resolve", winner, "--json")
        except Wrong as e:
            self.locked_out(place, e)
            return
        place.asked = False
        self.together(place, merged, f"deciding for {winner} ({questions[:3]})")

    def together(self, place, merged, what):
        self.check(place, merged, what)
        if self.currencies > 1:
            self.net_worth(place)
        self.check(self.hub, place.books, f"{what} on the {place.name}")
        place.common = place.books = self.hub.books
        place.restored = False
        place.remember_base()

    # -- Their life --

    def live(self):
        r = self.rng
        self.new_day(self.bank.today)
        if self.bank.provider == "lunchflow":
            self.laptop.tl("setup", "lunchflow", "a-key", "--base-url", self.bank.url)
        else:
            self.laptop.tl("setup", "simplefin", base64.b64encode(self.bank.url.encode()).decode())
        self.laptop.books = self.laptop.look()
        if self.rng.random() < 0.15 and self.passwords:  # Always one roll, so that a family is the same everywhere
            self.change_password(self.laptop)
        self.bank_sync(self.laptop)
        self.hub.start()
        self.hub.sign_in()
        for place in self.computers:
            self.link(place)
            self.hub_sync(place)
        actions = [(self.bank_sync, 5), (self.edit, 5), (self.tag, 3), (self.delete, 2), (self.split, self.splits), (self.unsplit, self.splits / 2),
                   (self.add_transaction, 2), (self.account, 2), (self.change_currency, self.currencies), (self.balance, 2), (self.rule, 1), (self.import_file, self.imports),
                   (self.recalculate, 0.5), (self.backup, 1), (self.compact, 0.3), (self.at_once, 1),
                   (self.change_password, (self.rng.choice([0, 0, 0.2]) if self.often is None else self.often) * self.passwords), (self.hub_sync, 6)]
        for _ in range(self.days):
            for place in self.computers + [self.hub]:
                if place.old and r.random() < 0.15:
                    self.update(place)
            for _ in range(r.choice([0, 1, 2, 3, 5])):
                place = r.choice(self.computers + [self.hub])
                if place.old and place is not self.hub:
                    r.choice([self.bank_sync, self.tag, self.import_file, self.compact, self.hub_sync])(place)
                    continue
                if place is self.hub:
                    action = r.choice([self.bank_sync, self.tag])
                else:
                    action = r.choices([a for a, _ in actions], [w for _, w in actions])[0]
                action(place)
            if self.bank.today < self.last_day:
                self.new_day(self.bank.today + dt.timedelta(days=1))
        self.reunion()
        if "evening" not in self.skip:
            self.evening()

    def update(self, place):
        self.note(f"{place.name}: updates to the new version")
        place.old, place.knows_files, place.knows_currencies, place.tl_path = False, True, True, self.tl
        place.saves_again = False
        if place is self.hub:
            place.server.terminate()
            place.server.wait(30)
            place.start()
        self.check(place, place.books, "updating")

    def reunion(self):
        """In the end everybody syncs, and then everybody has the same."""
        self.bank.down = {}
        self.note("everybody comes home")
        self.home = True
        for place in self.computers + [self.hub]:
            if place.old:
                self.update(place)
        for place in self.computers * 2:
            self.hub_sync(place)
            if place.asked:
                self.decide(place)
        self.bank_sync(self.laptop)
        for place in self.computers * 2:
            self.hub_sync(place)
            if place.asked:
                self.decide(place)
        for place in self.computers:
            wrong = differences(self.hub.look(), place.look())
            if wrong:
                raise Wrong(f"the {place.name} and the hub still aren't the same:\n  " + "\n  ".join(wrong[:20]))
            place.tl("doctor", "--json")
        for place in self.computers + [self.hub]:
            self.net_worth(place)

    def net_worth(self, place):
        """One total per currency, as the recipe for AIs says it. Never one of all together."""
        books, totals, latest = place.look(), collections.Counter(), collections.defaultdict(list)
        for b in books["balances"].values():
            latest[b["account"]].append(b)
        for account, balances in latest.items():
            last = max(b["time"] for b in balances)
            ends = {b["balance"] for b in balances if b["time"] == last}
            if len(ends) > 1:
                return  # Two at the same moment: either can be the latest
            totals[books["accounts"][account]["currency"]] += Decimal(ends.pop())
        ask = (lambda sql: place.tool("query", sql=sql)) if place is self.hub else (lambda sql: json.loads(place.tl("query", sql, "--json")))
        said = {currency: money(total) for currency, total in ask(NET_WORTH)["rows"]}
        if said != {currency: money(total) for currency, total in totals.items()}:
            raise Wrong(f"the net worth on the {place.name} is {said}, and not {dict(totals)}")
        self.note(f"{place.name}: net worth is {said}")

    def evening(self):
        """Today, after a sync, somebody types what their account has. That counts."""
        from zoneinfo import ZoneInfo
        for place in self.computers:
            self.bank_sync(place)
            today = dt.datetime.now(ZoneInfo(place.env["TZ"])).date()
            for i, a in sorted(place.books["accounts"].items()):
                if a["lf_id"]:
                    self.note(f"{place.name}: types a balance of 4321.00 for {a['name']} on {today}, where it's evening or not")
                    place.app("add_balance", account=i, balance="4321.00", day=str(today))
                    place.books = place.look()
                    latest = self.latest_balances(place.books)[i]
                    if abs(Decimal(latest["balance"])) != 4321:
                        raise Wrong(f"{a['name']} still has {latest['balance']} from {latest['time']}, not the 4321.00 typed for {today}")
                    break

    def stop(self):
        server = getattr(self.hub, "server", None)
        if server:
            server.kill()
            server.wait()
        self.bank.server.shutdown()


def one(seed, args):
    # Every other family starts with the older version, if there is one.
    family = Family(seed, args.days, args.tl, args.app, args.folder, args.old if seed % 2 else None, args.currencies)
    family.skip, family.often, family.imports = args.skip, args.passwords, args.imports
    family.splits, family.cut_offs = args.splits, args.cut_offs
    start = time.time()
    try:
        family.live()
        print(f"family {seed}: fine, {family.bank.provider}, {len(family.diary)} steps in {time.time() - start:.0f}s", flush=True)
        ok = True
    except Exception as e:
        ok = False
        said = str(e) if isinstance(e, Wrong) else __import__("traceback").format_exc()
        print(f"\nfamily {seed}: WRONG, {said}\n\nWhat happened before:\n  " + "\n  ".join(family.diary[-args.diary:])
              + f"\n\nThe same again: python3 scripts/household.py --seed {seed} --days {args.days} --imports {args.imports:g} --currencies {args.currencies:g}"
              + f" --splits {args.splits:g} --cut-offs {args.cut_offs:g}"
              + (f" --passwords {args.passwords:g}" if args.passwords is not None else "") + (" --old <released tl>" if args.old else "")
              + "\n", flush=True)
    finally:
        family.stop()
    if ok or not args.keep:
        shutil.rmtree(family.dir, ignore_errors=True)
    return ok


def main():
    built = os.path.join(ROOT, "target", "debug")
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--tl", default=os.path.join(built, "tl"))
    p.add_argument("--app", default=os.path.join(built, "examples", "as_the_app"))
    p.add_argument("--old", help="an older `tl`, that half of the families start with")
    p.add_argument("--seed", type=int, nargs="+", help="only this family, or these")
    p.add_argument("--first", type=int, default=int(dt.date.today().strftime("%y%m%d")) * 1000, help="the first seed")
    p.add_argument("--families", type=int, default=8)
    p.add_argument("--minutes", type=float, help="keep starting families for this long")
    p.add_argument("--jobs", type=int, default=3, help="how many at once")
    p.add_argument("--days", type=int, default=60)
    p.add_argument("--diary", type=int, default=1000, help="how many steps to print when something's wrong")
    p.add_argument("--passwords", type=float, help="how often they turn a password on or off (a sync with the hub is 6)")
    p.add_argument("--imports", type=float, default=2, help="how often they import a file (a sync with the hub is 6)")
    p.add_argument("--currencies", type=float, default=1,
                   help="how often they change the currency of an account. With more than 1, every family has several")
    p.add_argument("--splits", type=float, default=2, help="how often they split something (a sync with the hub is 6)")
    p.add_argument("--cut-offs", type=float, default=1, help="how many times more often a sync with the hub is cut off")
    p.add_argument("--skip", nargs="*", default=[], choices=["evening"],
                   help="leave out what's known to be wrong: a balance typed in the evening")
    p.add_argument("--keep", action="store_true", help="keep the folder of a family with a problem")
    args = p.parse_args()
    args.folder = tempfile.mkdtemp(prefix="household-")
    # Copies, so that building in the meantime doesn't change anything
    args.tl, args.app = (shutil.copy(program, args.folder) for program in (args.tl, args.app))
    args.old = args.old and shutil.copy(args.old, os.path.join(args.folder, "old-tl"))
    os.nice(10)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    try:
        until = time.time() + args.minutes * 60 if args.minutes and not args.seed else None
        last = 10**12 if until else args.first + args.families
        lock, results, seeds = threading.Lock(), [], iter(args.seed or range(args.first, last))

        def work():
            while not until or time.time() < until:
                with lock:
                    seed = next(seeds, None)
                if seed is None:
                    return
                results.append((seed, one(seed, args)))

        with ThreadPoolExecutor(args.jobs) as pool:
            for job in [pool.submit(work) for _ in range(args.jobs)]:
                job.result()
        wrong = sorted(seed for seed, ok in results if not ok)
        print(f"\n{len(results)} families, {len(wrong)} with a problem" + (f": {wrong}" if wrong else ""))
        sys.exit(1 if wrong else 0)
    finally:
        if not args.keep:
            shutil.rmtree(args.folder, ignore_errors=True)


if __name__ == "__main__":
    main()
