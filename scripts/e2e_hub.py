#!/usr/bin/env python3
"""End-to-end check of a `tl` binary as a hub, the way a remote agent uses it.

Runs `tl serve` in a throwaway data directory against an in-process fake
Lunch Flow API, signs in with OAuth (register -> authorize -> token, PKCE),
and drives the MCP tools over HTTP: status, sync, query, schema, tag,
query_write. Never touches the real ~/.treeline or keychain, and never calls
a real bank API.

Usage: python3 -I scripts/e2e_hub.py path/to/tl [--expect-version X]
Exit code 0 means every check passed.
"""

import argparse
import base64
import datetime as dt
import hashlib
import http.server
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

TX_DELAY_SECONDS = 2.0  # slow transactions endpoint: /health must stay responsive


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class FakeLunchFlow(http.server.BaseHTTPRequestHandler):
    """Two accounts, a balance each, three transactions each. Set
    FAIL_TRANSACTIONS to a status code to make Account 0's transactions fail."""

    FAIL_TRANSACTIONS = None

    def log_message(self, *args):
        pass

    def do_GET(self):
        path = urllib.parse.urlparse(self.path).path.removeprefix("/api/v1").strip("/")
        parts = path.split("/")
        today = dt.date.today()
        if parts == ["accounts"]:
            body = {
                "accounts": [
                    {"id": 1000 + i, "name": f"Account {i}", "institution_name": "Test Bank",
                     "currency": "USD", "status": "ACTIVE"}
                    for i in range(2)
                ],
                "total": 2,
            }
        elif len(parts) == 3 and parts[0] == "accounts" and parts[2] == "balance":
            body = {"balance": {"amount": 1234.56, "currency": "USD"}}
        elif (len(parts) == 3 and parts[0] == "accounts" and parts[2] == "transactions"
              and parts[1] == "1000" and FakeLunchFlow.FAIL_TRANSACTIONS):
            self.send_response(FakeLunchFlow.FAIL_TRANSACTIONS)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        elif len(parts) == 3 and parts[0] == "accounts" and parts[2] == "transactions":
            time.sleep(TX_DELAY_SECONDS)
            acct = parts[1]
            body = {
                "transactions": [
                    {"id": f"tx-{acct}-{i}", "accountId": acct, "amount": -10.5 - i,
                     "currency": "USD", "date": str(today - dt.timedelta(days=i)),
                     "merchant": f"Shop {i}", "description": f"PURCHASE {i}",
                     "isPending": False}
                    for i in range(3)
                ],
                "total": 3,
            }
        elif len(parts) == 3 and parts[0] == "accounts" and parts[2] == "holdings":
            sec = {"tickerSymbol": "TMKT", "figi": None, "cusp": "111111111", "isin": None,
                   "name": "TOTAL MARKET INDEX", "currency": "USD"}
            body = {"holdings": [{"security": sec, "quantity": 100, "price": 25.5, "value": 2550.0,
                                  "costBasis": 2000.0, "currency": "USD"}],
                    "totalValue": 2550.0, "currency": "USD"}
        else:
            self.send_response(404)
            self.end_headers()
            return
        data = json.dumps(body).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def request(method, url, data=None, headers=None, form=False, timeout=60):
    headers = dict(headers or {})
    body = None
    if data is not None:
        if form:
            body = urllib.parse.urlencode(data).encode()
            headers["Content-Type"] = "application/x-www-form-urlencoded"
        else:
            body = json.dumps(data).encode()
            headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    opener = urllib.request.build_opener(NoRedirect)
    try:
        resp = opener.open(req, timeout=timeout)
        return resp.status, dict(resp.headers), resp.read().decode()
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers), e.read().decode()


class Checks:
    def __init__(self):
        self.failed = []

    def ok(self, cond, label, detail=""):
        print(f"  {'PASS' if cond else 'FAIL'}  {label}" + (f": {detail}" if detail and not cond else ""))
        if not cond:
            self.failed.append(label)
        return cond


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("tl")
    ap.add_argument("--expect-version")
    args = ap.parse_args()
    tl = os.path.abspath(args.tl)
    c = Checks()

    work = tempfile.mkdtemp(prefix="tl-e2e-")
    home = os.path.join(work, "home")
    data_dir = os.path.join(work, "treeline")
    os.makedirs(home)
    os.makedirs(data_dir)
    master = secrets.token_hex(32)
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": home,
        "TREELINE_DIR": data_dir,
        "TL_HUB_TOKEN": master,
        "TL_KEYCHAIN_SERVICE": "treeline-verify-e2e",
        "TREELINE_DISABLE_UPDATE_CHECKS": "1",
    }

    fake = http.server.ThreadingHTTPServer(("127.0.0.1", 0), FakeLunchFlow)
    threading.Thread(target=fake.serve_forever, daemon=True).start()
    fake_base = f"http://127.0.0.1:{fake.server_address[1]}/api/v1"

    server = None
    try:
        print("CLI")
        out = subprocess.run([tl, "--version"], env=env, capture_output=True, text=True, timeout=60)
        c.ok(out.returncode == 0, "tl --version runs", out.stderr[-300:])
        if args.expect_version:
            c.ok(args.expect_version in out.stdout, f"version is {args.expect_version}", out.stdout.strip())
        out = subprocess.run([tl, "setup", "lunchflow", "test-key", "--base-url", fake_base],
                             env=env, capture_output=True, text=True, timeout=120)
        c.ok(out.returncode == 0, "tl setup lunchflow (fake API)", (out.stdout + out.stderr)[-500:])

        print("Hub")
        port = free_port()
        base = f"http://127.0.0.1:{port}"
        log_path = os.path.join(work, "serve.log")
        log = open(log_path, "w")
        server = subprocess.Popen([tl, "serve", "--port", str(port)], env=env, stdout=log, stderr=log)
        up = False
        for _ in range(120):
            try:
                if request("GET", f"{base}/health", timeout=2)[0] == 200:
                    up = True
                    break
            except OSError:
                pass
            time.sleep(0.5)
        if not c.ok(up, "hub answers /health"):
            raise SystemExit(1)

        # OAuth: register -> authorize (master token) -> token, with PKCE.
        status, _, body = request("POST", f"{base}/register",
                               {"redirect_uris": ["http://localhost/cb"], "client_name": "e2e"})
        c.ok(status == 201, "OAuth register", body[:300])
        client_id = json.loads(body)["client_id"]
        verifier = secrets.token_urlsafe(48)
        challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
        status, headers, body = request("POST", f"{base}/authorize", {
            "hub_token": master, "redirect_uri": "http://localhost/cb", "state": "s",
            "code_challenge": challenge, "code_challenge_method": "S256",
            "client_id": client_id, "scope": "read write",
        }, form=True)
        location = headers.get("location") or headers.get("Location") or ""
        code = urllib.parse.parse_qs(urllib.parse.urlparse(location).query).get("code", [""])[0]
        c.ok(status == 302 and code, "OAuth authorize with master token", f"{status} {body[:200]}")
        status, _, body = request("POST", f"{base}/token", {
            "grant_type": "authorization_code", "code": code, "code_verifier": verifier,
            "redirect_uri": "http://localhost/cb", "client_id": client_id,
        }, form=True)
        c.ok(status == 200, "OAuth token exchange", body[:300])
        access = json.loads(body)["access_token"]

        rpc_id = [0]

        def mcp(method, params=None, timeout=120):
            rpc_id[0] += 1
            status, _, body = request("POST", f"{base}/mcp",
                                   {"jsonrpc": "2.0", "id": rpc_id[0], "method": method, "params": params or {}},
                                   headers={"Authorization": f"Bearer {access}",
                                            "Accept": "application/json, text/event-stream"},
                                   timeout=timeout)
            if status != 200:
                return status, None
            return status, json.loads(body)

        def tool(name, arguments=None, timeout=120):
            status, resp = mcp("tools/call", {"name": name, "arguments": arguments or {}}, timeout)
            if resp is None or "result" not in resp:
                return False, f"HTTP {status} {resp}"
            result = resp["result"]
            text = result["content"][0]["text"]
            if result.get("isError"):
                return False, text
            try:
                return True, json.loads(text)
            except json.JSONDecodeError:
                return True, text

        status, resp = mcp("tools/list")
        names = sorted(t["name"] for t in (resp or {}).get("result", {}).get("tools", []))
        c.ok({"status", "query", "query_write", "sync", "tag", "schema"} <= set(names),
             "tools/list has the core tools", str(names))

        ok, ver = tool("version")
        if not isinstance(ver, dict):
            ok, ver = False, {"unexpected": str(ver)[:200]}
        c.ok(ok and ver.get("build") in ("release", "development") and ver.get("update_available") is False,
             "version tool reports build type, no false update", str(ver)[:300])
        if args.expect_version:
            c.ok(ok and ver.get("current_version") == args.expect_version and ver.get("build") == "release",
                 f"version tool reports release {args.expect_version}", str(ver)[:300])

        print("MCP: status before sync")
        ok, st = tool("status")
        c.ok(ok, "status", str(st)[:300])
        lf = next((i for i in st.get("integrations", []) if i["name"] == "lunchflow"), None) if ok else None
        c.ok(lf is not None and lf["last_synced_at"] is None, "lunchflow listed, never synced", str(lf))

        print("MCP: sync (fake bank, slow transactions)")
        result = {}
        t = threading.Thread(target=lambda: result.update(r=tool("sync", timeout=300)))
        start = time.time()
        t.start()
        time.sleep(TX_DELAY_SECONDS / 2)
        h0 = time.time()
        health = request("GET", f"{base}/health", timeout=10)[0]
        health_secs = time.time() - h0
        c.ok(health == 200 and health_secs < 1.5, "/health responsive mid-sync", f"{health} in {health_secs:.2f}s")
        t.join()
        ok, sync = result["r"]
        c.ok(ok, f"sync completed in {time.time() - start:.1f}s", str(sync)[:400])
        if ok:
            r = sync["results"][0]
            c.ok(r["transaction_stats"]["new"] == 6, "sync imported 6 new transactions", str(r["transaction_stats"]))

        print("MCP: status after sync")
        ok, st = tool("status")
        lf = next((i for i in st.get("integrations", []) if i["name"] == "lunchflow"), None) if ok else None
        c.ok(bool(lf and lf["last_synced_at"]), "last_synced_at recorded", str(lf))
        c.ok(ok and st["total_transactions"] == 6, "status counts 6 transactions", str(st.get("total_transactions")))
        c.ok(ok and all(a.get("balance_as_of") for a in st["accounts"]), "accounts report balance_as_of")

        print("MCP: query, schema, writes, tags")
        ok, q = tool("query", {"sql": "SELECT COUNT(*) FROM transactions WHERE description ILIKE '%purchase%'"})
        c.ok(ok and q["rows"][0][0] == 6, "query via transactions view", str(q)[:300])
        ok, s = tool("schema", {"table": "transactions"})
        c.ok(ok, "schema for transactions", str(s)[:200])
        ok, w = tool("query", {"sql": "DELETE FROM sys_transactions"})
        c.ok(not ok, "query refuses writes")

        ok, q = tool("query", {"sql": "SELECT transaction_id FROM transactions ORDER BY transaction_id LIMIT 1"})
        tx_id = q["rows"][0][0] if ok else ""
        ok, _ = tool("tag", {"tags": "groceries,food", "transaction_ids": [tx_id]})
        ok2, _ = tool("tag", {"tags": "dining", "transaction_ids": [tx_id], "replace": True})
        ok3, q = tool("query", {"sql": f"SELECT tags FROM transactions WHERE transaction_id = '{tx_id}'"})
        c.ok(ok and ok2 and ok3 and q["rows"][0][0] == ["dining"], "tag, then tag with replace", str(q)[:200])

        # A manual account with a 60-day-old balance shows up as stale.
        acct = "00000000-0000-4000-8000-00000000e2e0"
        old = str(dt.datetime.now(dt.timezone.utc).date() - dt.timedelta(days=60))  # status counts days in UTC
        ok, w = tool("query_write", {"sql":
            f"INSERT INTO sys_accounts (account_id, name, currency, is_manual, created_at, updated_at) "
            f"VALUES ('{acct}', 'E2E House', 'USD', true, TIMESTAMP '{old} 00:00:00', TIMESTAMP '{old} 00:00:00')"})
        c.ok(ok, "query_write inserts a manual account", str(w)[:300])
        ok, w = tool("query_write", {"sql":
            f"INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, created_at, updated_at) "
            f"VALUES ('e2e-snap', '{acct}', 500000, TIMESTAMP '{old} 12:00:00', TIMESTAMP '{old} 12:00:00', TIMESTAMP '{old} 12:00:00')"})
        c.ok(ok, "query_write inserts a balance snapshot", str(w)[:300])
        ok, st = tool("status")
        stale = [b for b in st.get("stale_manual_balances", [])] if ok else []
        c.ok(len(stale) == 1 and stale[0]["name"] == "E2E House" and stale[0]["days_old"] == 60,
             "stale_manual_balances flags the 60-day-old manual balance", str(stale))

        print("MCP: retried write with an idempotency key")
        retry_sql = (f"INSERT INTO sys_balance_snapshots (snapshot_id, account_id, balance, snapshot_time, created_at, updated_at) "
                     f"VALUES ('e2e-retry', '{acct}', 1, TIMESTAMP '{old} 13:00:00', TIMESTAMP '{old} 13:00:00', TIMESTAMP '{old} 13:00:00')")
        ok1, w1 = tool("query_write", {"sql": retry_sql, "idempotency_key": "e2e-retry-1"})
        ok2, w2 = tool("query_write", {"sql": retry_sql, "idempotency_key": "e2e-retry-1"})
        replays = [w.get("replayed") if isinstance(w, dict) else None for w in (w1, w2)]
        ok, n = tool("query", {"sql": "SELECT count(*) FROM sys_balance_snapshots WHERE snapshot_id = 'e2e-retry'"})
        rows = n.get("rows") if ok and isinstance(n, dict) else None
        c.ok(ok1 and ok2 and replays == [False, True] and rows == [[1]],
             "same idempotency_key twice writes once and reports replayed", f"{replays} {rows}")
        ok, w = tool("query_write", {"sql": retry_sql.replace("e2e-retry'", "e2e-retry-2'"), "idempotency_key": "e2e-retry-1"})
        c.ok(not ok, "reusing a key for different SQL is refused", str(w)[:200])

        print("MCP: holdings (opt-in)")
        ok, hs = tool("holdings_settings")
        accts = hs.get("accounts", []) if ok and isinstance(hs, dict) else []
        c.ok(len(accts) == 2 and not any(a.get("holdings_enabled") for a in accts),
             "holdings_settings lists Lunch Flow accounts, all off", str(hs)[:300])
        ok, hs = tool("holdings_settings", {"enable": ["Account 0"]})
        on = [a["name"] for a in hs.get("accounts", []) if a.get("holdings_enabled")] if ok and isinstance(hs, dict) else []
        c.ok(on == ["Account 0"], "holdings_settings enables one account", str(hs)[:300])
        ok, res = tool("sync", {"integration": "lunchflow"})
        h = (res.get("results") or [{}])[0].get("holdings") if ok and isinstance(res, dict) else None
        c.ok(isinstance(h, dict) and h.get("saved") == 1 and h.get("positions") == 1,
             "sync saves holdings for the enabled account only", str(h)[:300])
        ok, rows = tool("query", {"sql": "SELECT account_name, ticker, value::VARCHAR, gain::VARCHAR FROM holdings"})
        c.ok(ok and isinstance(rows, dict) and rows.get("rows") == [["Account 0", "TMKT", "2550.00", "550.00"]],
             "holdings view shows the position with gain", str(rows)[:300])

        print("MCP: asset-class breakdowns")
        ok, rep = tool("holdings_classify")
        unc = [u.get("ticker") for u in rep.get("unclassified", [])] if ok and isinstance(rep, dict) else None
        c.ok(unc == ["TMKT"] and rep.get("classified_percent") in ("0", 0),
             "holdings_classify with no arguments lists unclassified holdings", str(rep)[:300])
        ok, bad = tool("holdings_classify", {"securities": ["TMKT"], "breakdown": [
            {"asset_class": "stock", "region": "domestic", "percent": 60}, {"asset_class": "bond", "percent": 30}]})
        c.ok(not ok and "add up to 90" in str(bad), "breakdowns that don't add up to 100 are refused", str(bad)[:200])
        ok, saved = tool("holdings_classify", {"securities": ["TMKT"], "source": "e2e fact sheet", "as_of": "2026-01-31", "breakdown": [
            {"asset_class": "stock", "region": "domestic", "percent": 60},
            {"asset_class": "stock", "region": "international", "percent": 30},
            {"asset_class": "bond", "percent": 10}]})
        s0 = (saved.get("saved") or [{}])[0] if ok and isinstance(saved, dict) else {}
        c.ok(s0.get("security_key") == "cusip:111111111" and s0.get("as_of") == "2026-01-31",
             "holdings_classify saves a dated breakdown", str(saved)[:300])
        ok, rows = tool("query", {"sql": "SELECT source, len(breakdown) FROM sys_allocation_snapshots"})
        c.ok(ok and isinstance(rows, dict) and rows.get("rows") == [["e2e fact sheet", 3]],
             "breakdown is stored with its source", str(rows)[:300])

        print("MCP: sync issues")
        FakeLunchFlow.FAIL_TRANSACTIONS = 503
        ok, res = tool("sync", {"integration": "lunchflow"})
        FakeLunchFlow.FAIL_TRANSACTIONS = None
        r0 = (res.get("results") or [{}])[0] if ok and isinstance(res, dict) else {}
        issues = r0.get("issues") or []
        c.ok(len(issues) == 1 and issues[0].get("kind") == "retry_later" and issues[0].get("code") == "http.503"
             and issues[0].get("account_name") == "Account 0" and len(r0.get("provider_warnings") or []) == 1,
             "a failed provider request comes back as a retry_later issue for its account", str(r0)[:400])

        print("Hub log")
        log.flush()
        text = open(log_path).read()
        c.ok(master not in text, "master token never printed")
        c.ok("mcp: sync finished" in text, "tool timing logged")
    finally:
        if server:
            server.terminate()
            try:
                server.wait(10)
            except subprocess.TimeoutExpired:
                server.kill()
        fake.shutdown()
        shutil.rmtree(work, ignore_errors=True)

    print()
    if c.failed:
        print(f"E2E FAILED: {len(c.failed)} check(s): {', '.join(c.failed)}")
        sys.exit(1)
    print("E2E PASSED")


if __name__ == "__main__":
    main()
