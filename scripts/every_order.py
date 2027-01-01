#!/usr/bin/env python3
"""Two computers and a hub do a few things, in every order there is.

household.py tries long random stories, and finds what somebody runs into by chance.
This tries all the short ones: everything that can happen to one transaction, and every
place where a sync with the hub can be cut off. Whenever there's a question, it goes on
with both answers. After every step, each place has to have what household.py's rules say.

    cargo build -p treeline-cli && cargo build -p treeline-core --example as_the_app
    python3 scripts/every_order.py --steps 3                    # a few minutes
    python3 scripts/every_order.py --path "hub bank, laptop pull unsaved, laptop split, laptop sync hub"

It takes the real programs, in a folder that's thrown away. The last step is always a
sync, because nothing else shows whether the ones before were all right.
"""

import argparse
import copy
import hashlib
import http.client
import http.server
import json
import multiprocessing
import os
import queue
import shutil
import signal
import socket
import sys
import tempfile
import threading
import time
import traceback
import urllib.parse
from decimal import Decimal

import household
from household import Bank, Family, Hub, Place, Wrong, differences, merge, money

KNOWN, NEW = "100-1", "100-2"  # A transaction everybody has, and one the bank sends next


class SmallBank(Bank):
    """One account. Everybody knows its first transaction."""

    def __init__(self, today):
        self.today, self.provider, self.down, self.says_currency, self.files = today, "lunchflow", {}, True, {}
        self.accounts = {"100": {"name": "Checking", "kind": "asset", "opening": Decimal(1000), "currency": "USD"}}
        self.transactions = {
            i: {"account": "100", "date": str(today), "settled": today, "amount": amount, "description": what, "merchant": "Some shop"}
            for i, amount, what in [(KNOWN, "-50.00", "Shop"), (NEW, "-90.00", "Kiosk")]}
        self.sent = {KNOWN}
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), self.handler())
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}/api/v1"

    def settled(self, number):
        return {i: t for i, t in super().settled(number).items() if i in self.sent}


class Cable:
    """What's between the computers and the hub. It can be cut when the hub is about to
    accept what a computer sends ("lost"), or when it says that it did ("unanswered")."""

    def __init__(self, world):
        self.world, self.cut, self.was_cut, self.before = world, None, False, {}
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), self.handler())
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"

    def handler(cable):  # noqa: N805
        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def pass_on(self):
                body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
                url = urllib.parse.urlparse(self.path)
                base = urllib.parse.parse_qs(url.query).get("base_hash", [None])[0]
                accepts = url.path == "/api/push" and base in (None, file_hash(cable.world.hub))
                if accepts:
                    cable.before = keep(cable.world.syncing)
                    if cable.cut == "lost":
                        return self.hang_up()
                hub = http.client.HTTPConnection("127.0.0.1", cable.world.hub.port, timeout=180)
                headers = {k: v for k, v in self.headers.items() if k.lower() not in ("host", "connection")}
                hub.request(self.command, self.path, body, headers)
                answer = hub.getresponse()
                data = answer.read()
                hub.close()
                if accepts and answer.status != 200:
                    raise Wrong(f"the hub didn't accept it: {answer.status} {data[:300]}")
                if accepts and cable.cut == "unanswered":
                    return self.hang_up()
                self.send_response(answer.status)
                for name, value in answer.getheaders():
                    if name.lower() not in ("connection", "transfer-encoding", "content-length", "date", "server"):
                        self.send_header(name, value)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def hang_up(self):
                cable.was_cut = True
                self.close_connection = True
                self.connection.shutdown(socket.SHUT_RDWR)

            do_GET = do_POST = do_DELETE = pass_on

        return Handler


BASE, LINK = ".treeline.base.duckdb", "hub.json"


def keep(place):
    """What a computer knows about its last sync"""
    kept = {}
    for name in (BASE, LINK):
        path = os.path.join(place.dir, name)
        if os.path.exists(path):
            with open(path, "rb") as f:
                kept[name] = f.read()
    return kept


def put_back(place, kept, *names):
    for name in names:
        with open(os.path.join(place.dir, name), "wb") as f:
            f.write(kept[name])


def file_hash(place, name="treeline.duckdb"):
    path = os.path.join(place.dir, name)
    if not os.path.exists(path):
        return None
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


class World(Family):
    """A family with one bank account, that never does anything by chance."""

    def __init__(self, tl, app, folder):
        super().__init__(0, 1, tl, app, folder)
        self.bank.server.shutdown()
        self.bank = SmallBank(self.last_day)
        self.home, self.passwords, self.currency = True, False, "USD"
        self.cable, self.syncing = Cable(self), None
        self.places = {"laptop": self.laptop, "desktop": self.desktop, "hub": self.hub}
        for place in self.places.values():
            place.env["TZ"] = "UTC"
            with open(os.path.join(place.dir, "settings.json"), "w") as f:
                json.dump({"app": {"currency": "USD"}}, f)
        self.hub.look = lambda: Place.look(self.hub)  # It isn't always running

    def begin(self):
        """Everybody has the first transaction."""
        self.new_day(self.last_day)
        self.laptop.tl("setup", "lunchflow", "a-key", "--base-url", self.bank.url)
        self.laptop.books = self.laptop.look()
        self.bank_sync(self.laptop)
        self.hub.start()
        real, self.hub.url = self.hub.url, self.cable.url
        for place in self.computers:
            self.syncing = place
            self.hub.url = self.cable.url
            link = self.hub.form
            self.hub.form = lambda path, **data: (setattr(self.hub, "url", real), link(path, **data))[1]
            self.link(place)
            self.hub.form = link
            place.tl("hub", "push" if place is self.laptop else "pull", "--json")
            self.check(place, self.laptop.books, "the first sync")
            place.common = place.agreed = place.books
            place.remember_base()
        self.check(self.hub, self.laptop.books, "the first push")
        for place in self.computers:
            place.common = place.agreed = place.books = self.hub.books
        self.stop_hub()
        self.bank.sent.add(NEW)

    def stop_hub(self):
        self.hub.server.terminate()
        self.hub.server.wait(30)

    # -- Going back to try something else --

    STATE = ("books", "common", "agreed", "restored", "base", "base_lock")

    def save(self, name):
        folder = os.path.join(self.dir, "saved-" + name)
        shutil.rmtree(folder, ignore_errors=True)
        for place in self.places.values():
            shutil.copytree(place.dir, os.path.join(folder, place.name), ignore=shutil.ignore_patterns("backups", ".duckdb"))
        state = {n: {k: getattr(p, k, None) for k in self.STATE} for n, p in self.places.items()}
        return folder, copy.deepcopy(state)

    def load(self, saved):
        folder, state = saved
        for place in self.places.values():
            for entry in os.scandir(place.dir):
                if entry.name not in ("backups", ".duckdb"):
                    shutil.rmtree(entry.path) if entry.is_dir(follow_symlinks=False) else os.unlink(entry.path)
            shutil.rmtree(os.path.join(place.dir, "backups"), ignore_errors=True)
            shutil.copytree(os.path.join(folder, place.name), place.dir, dirs_exist_ok=True)
        for name, values in copy.deepcopy(state).items():
            for k, v in values.items():
                setattr(self.places[name], k, v)

    # -- What can happen now --

    def subject(self, place):
        """The transaction it's all about, and its parts if it's split."""
        rows = place.books["transactions"].values()
        of = {t["lf_id"]: t for t in rows if t["lf_id"]}
        t = of.get(NEW) or of.get(KNOWN)
        parts = sorted((p for p in rows if t and p["parent"] == t["id"] and not p["deleted"]), key=lambda p: p["description"])
        return t, parts

    def changes(self, place):
        t, parts = self.subject(place)
        whole = t is not None and not t["deleted"]
        there = {row["lf_id"] for row in place.books["transactions"].values()}
        can = {"bank": not self.bank.sent <= there, "tag": whole or parts}
        if place is not self.hub:
            can |= {"split": whole, "unsplit": parts, "delete": whole, "remove": place.books["accounts"]}
        return [f"{place.name} {what}" for what, possible in can.items() if possible]

    def expect(self, place):
        """What should come out of a sync, and what has to be decided first"""
        if self.link_hash(place) == file_hash(self.hub) and not place.restored:
            return True, place.books, []  # Nobody else did anything, so the hub takes it as it is
        return False, *merge(self.bank, place.common, place.books, self.hub.books, place.restored)

    @staticmethod
    def link_hash(place):
        with open(os.path.join(place.dir, LINK)) as f:
            return json.load(f).get("baseHash")

    def syncs(self, place, last):
        same = lambda a, b: not differences(a, b)
        as_it_was = file_hash(place) == self.link_hash(place)
        if as_it_was:
            if self.link_hash(place) == file_hash(self.hub) and same(place.common, place.books):
                return []
            return [f"{place.name} pull"] + [f"{place.name} pull {cut}" for cut in ("unsaved", "half-saved")] * (not last)
        _, _, questions = self.expect(place)
        syncs = [f"{place.name} sync {answer}".strip() for answer in (("local", "hub") if questions else ("",))]
        return syncs + [f"{sync} {cut}" for sync in syncs for cut in ("lost", "unanswered", "unsaved")] * (not last)

    def possible(self, last, previous=None):
        found = [sync for place in self.computers for sync in self.syncs(place, last)]
        if last:
            return found
        order = list(self.places)
        for name, place in self.places.items():
            # What two of them do by themselves is the same the other way around.
            who, what = (previous or "hub sync").split()[:2]
            if what in ("sync", "pull") or order.index(who) <= order.index(name):
                found += self.changes(place)
        return found

    # -- Doing it --

    def happen(self, step):
        name, what, *how = step.split()
        place = self.places[name]
        self.note(step)
        if what in ("sync", "pull"):
            self.hub.start()
            self.syncing, self.cable.cut, self.cable.was_cut = place, None, False
            try:
                getattr(self, "do_" + what)(place, *how)
            finally:
                self.stop_hub()
        else:
            getattr(self, "do_" + what)(place)

    def do_bank(self, place):
        expected = self.after_bank_sync(place.books)
        place.tl("sync", "--json")
        self.check(place, expected, "syncing with the bank")

    def do_tag(self, place):
        t, parts = self.subject(place)
        t = parts[0] if parts else t
        after = copy.deepcopy(place.books)
        after["transactions"][t["id"]]["tags"] = t["tags"] + [place.name] * (place.name not in t["tags"])
        place.tl("tag", place.name, "--ids", t["id"], "--json")
        self.check(place, after, "tagging")

    def do_split(self, place):
        t, _ = self.subject(place)
        first = money(Decimal(t["amount"]) / (5 if place is self.laptop else 10))
        parts = [{"description": f"{place.name} 1", "amount": first},
                 {"description": f"{place.name} 2", "amount": money(Decimal(t["amount"]) - Decimal(first))}]
        after = copy.deepcopy(place.books)
        after["transactions"][t["id"]]["deleted"] = "now"
        for n, part in enumerate(parts):
            row = self.new_row(t["account"], part["amount"], part["description"], t["date"], parent=t["id"], tags=list(t["tags"]))
            after["transactions"][f"?{n}"] = {**row, "id": f"?{n}"}
        self.click(place, "split", None, id=t["id"], parts=parts)
        self.check(place, after, "splitting")

    def do_unsplit(self, place):
        t, parts = self.subject(place)
        after = copy.deepcopy(place.books)
        after["transactions"][t["id"]]["deleted"] = None
        for part in parts:
            after["transactions"][part["id"]]["deleted"] = "now"
        self.click(place, "unsplit", None, id=t["id"])
        self.check(place, after, "undoing a split")

    def do_delete(self, place):
        t, _ = self.subject(place)
        after = copy.deepcopy(place.books)
        after["transactions"][t["id"]]["deleted"] = "now"
        self.click(place, "delete", None, ids=[t["id"]])
        self.check(place, after, "deleting")

    def do_remove(self, place):
        (account,) = place.books["accounts"]
        after = copy.deepcopy(place.books)
        for table, rows in after.items():
            if table in ("accounts", "transactions", "balances"):
                rows.clear()
        self.click(place, "remove_account", None, id=account)
        self.check(place, after, "removing the account")

    def do_pull(self, place, cut=None):
        """What the app does if nothing changed here. It's stopped before it saves what it
        needs for the next time ("unsaved"), or halfway through that."""
        before, was = keep(place), (place.common, place.agreed)
        place.tl("hub", "pull", "--json")
        self.check(place, self.hub.books, "getting the hub's data")
        place.books = place.common = place.agreed = self.hub.books
        if cut:
            put_back(place, before, *((BASE, LINK) if cut == "unsaved" else (LINK,)))
            place.common, place.agreed = was[0] if cut == "unsaved" else place.common, was[1]
        place.remember_base()

    def pull_instead(self, place):
        """Somebody types that, although it would replace what changed here."""
        try:
            place.tl("hub", "pull", "--json")
        except Wrong as e:
            if "unsynced_changes" not in str(e):
                raise
            self.check(place, place.books, "pulling with changes that the hub hasn't got")
        else:
            raise Wrong("pulling replaced changes that the hub hasn't got")

    def do_sync(self, place, *how):
        answer = how[0] if how and how[0] in ("local", "hub") else None
        cut = how[-1] if how and how[-1] in ("lost", "unanswered", "unsaved") else None
        as_it_is, merged, questions = self.expect(place)
        hub_had, before = self.hub.books, (place.common, place.agreed)
        if not cut and differences(place.common, place.books) and differences(hub_had, place.books):
            self.pull_instead(place)
        if questions and not cut and answer == "local":
            if json.loads(place.tl("hub", "push", "--json"))["status"] != "conflict":
                raise Wrong(f"it wasn't asked, although {questions}")
            self.check(place, place.books, "being asked")
            self.check(self.hub, hub_had, "somebody being asked")
        if questions:
            merged, _ = merge(self.bank, place.common, place.books, hub_had, place.restored, "mine" if answer == "local" else "theirs")
        self.cable.cut = cut
        try:
            said = json.loads(place.tl("hub", *(("resolve", answer) if questions else ("push",)), "--json"))["status"]
            if said == "conflict":
                raise Wrong("it was asked, although nobody changed the same thing twice:\n" + place.tl("hub", "conflicts", "--json")[-3000:])
        except Wrong:
            if not self.cable.was_cut:
                raise
        self.check(place, merged, f"this sync ({questions})" if questions else "this sync")
        if cut == "lost":
            self.check(self.hub, hub_had, "somebody's sync that didn't arrive")
        else:
            self.check(self.hub, place.books, f"the {place.name}'s sync")
            place.books = self.hub.books
        # Once the merged data is here, both have in common what the hub had. Once the hub
        # said that it got it too, it's all of it.
        halfway = before if as_it_is else (hub_had, hub_had)
        if cut == "unsaved" and self.cable.before:
            put_back(place, self.cable.before, BASE)
            place.common, place.agreed = halfway[0], self.hub.books
        elif cut and self.cable.was_cut:
            place.common, place.agreed = halfway
        else:
            place.common = place.agreed = self.hub.books
        self.cable.before = {}
        place.remember_base()

    # -- Whether it was like this before --

    def key(self):
        """The same for two situations that only differ in ids and times, or in which of the
        two computers is which."""
        def of(names):
            swap = {"laptop": names[0], "desktop": names[1]}
            labels, moments = {}, set()
            states = [getattr(self.places[n], k) for n in names for k in ("books", "common", "agreed")] + [self.hub.books]
            for state in states:
                moments |= {t["deleted"] for t in state["transactions"].values() if t["deleted"]}
            moment = {m: n for n, m in enumerate(sorted(moments))}
            rename = lambda text: " ".join(swap.get(w, w) for w in text.split(" ")) if isinstance(text, str) else text
            told = []
            for state in states:
                rows = state["transactions"]
                says = lambda t: [t["lf_id"], rename(t["description"]), t["amount"], sorted(map(rename, t["tags"])), t["notes"], moment.get(t["deleted"])]
                full = lambda t: json.dumps([says(rows[t["parent"]]) if t["parent"] in rows else t["parent"] and "gone", says(t)])
                label = lambda i: labels.setdefault(i, len(labels))
                told.append([label(i) for i in state["accounts"]])
                ordered = sorted(rows.values(), key=full)
                told.append([[label(t["id"]), full(t)] for t in ordered])
                told.append(sorted([b["balance"], b["source"]] for b in state["balances"].values()))
            hub = file_hash(self.hub)
            for name in names:
                place = self.places[name]
                known = self.link_hash(place)
                told.append([known == hub, known == file_hash(place), bool(place.restored)])
            return json.dumps(told)
        return hashlib.sha256(min(of(["laptop", "desktop"]), of(["desktop", "laptop"])).encode()).hexdigest()


def explore(world, path, args, seen, count):
    """Everything that can happen next, and after that"""
    left = args.steps - len(path)
    saved = None
    for step in world.possible(left == 1, path[-1] if path else None):
        saved = saved or world.save(str(len(path)))
        try:
            world.happen(step)
            count["steps"] += 1
        except Exception as e:
            said = str(e) if isinstance(e, Wrong) else traceback.format_exc()
            print(f"\nWRONG: {', '.join([*path, step])}\n  after the last step: {said}\n", flush=True)
            count["wrong"] += 1
            world.load(saved)
            continue
        if left > 1:
            key = world.key()
            mine = len(path) + 1 != args.share_at or int(key[:8], 16) % args.shares == args.share
            if mine and seen.get(key, 0) < left - 1:
                seen[key] = left - 1
                if len(path) < 2:  # Whoever has nothing to do goes on with it
                    with args.waiting.get_lock():
                        args.waiting.value += 1
                    args.queue.put([*path, step])
                else:
                    explore(world, [*path, step], args, seen, count)
        world.load(saved)


def work(number, args, seen, results):
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    count, world = {"steps": 0, "wrong": 0}, None
    try:
        world = World(args.tl, args.app, os.path.join(args.folder, f"world-{number}"))
        world.begin()
        start = world.save("start")
        while args.waiting.value:
            try:
                path = args.queue.get(timeout=1)
            except queue.Empty:
                continue
            try:
                world.load(start)
                for step in path:
                    world.happen(step)
                explore(world, path, args, seen, count)
            finally:
                with args.waiting.get_lock():
                    args.waiting.value -= 1
    except Exception:
        traceback.print_exc()
        count["wrong"] += 1
    finally:
        if world:
            world.stop()
        results.put(count)


def main():
    built = os.path.join(household.ROOT, "target", "debug")
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--tl", default=os.path.join(built, "tl"))
    p.add_argument("--app", default=os.path.join(built, "examples", "as_the_app"))
    p.add_argument("--steps", type=int, default=3, help="how many things happen, with a sync at the end")
    p.add_argument("--path", help="only this, step by step")
    p.add_argument("--jobs", type=int, default=4)
    p.add_argument("--shares", type=int, default=1, help="divide the work between this many computers")
    p.add_argument("--share", type=int, default=0, help="which part of it this one does, from 0")
    args = p.parse_args()
    args.share_at = 2
    args.folder = tempfile.mkdtemp(prefix="every-order-")
    args.tl, args.app = (shutil.copy(program, args.folder) for program in (args.tl, args.app))
    try:
        if args.path:
            world = World(args.tl, args.app, os.path.join(args.folder, "world"))
            world.begin()
            for step in args.path.split(", "):
                world.happen(step)
                print(f"{step}: fine")
            world.stop()
            return
        with multiprocessing.Manager() as manager:
            seen, results = manager.dict(), multiprocessing.Queue()
            args.queue, args.waiting = multiprocessing.Queue(), multiprocessing.Value("i", 1)
            args.queue.put([])
            start = time.time()
            workers = [multiprocessing.Process(target=work, args=(n, args, seen, results)) for n in range(args.jobs)]
            for w in workers:
                w.start()
            counts = [results.get() for _ in workers]
            for w in workers:
                w.join()
            wrong = sum(c["wrong"] for c in counts)
            print(f"\n{sum(c['steps'] for c in counts)} steps from {len(seen) + 1} situations in {time.time() - start:.0f}s, {wrong} wrong")
            sys.exit(1 if wrong else 0)
    finally:
        shutil.rmtree(args.folder, ignore_errors=True)


if __name__ == "__main__":
    main()
