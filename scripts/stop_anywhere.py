#!/usr/bin/env python3
"""Stop Treeline at every single step while it takes over data, with and without a password.

A database with a password can't be opened without its `encryption.json`. So whenever a
hub or a computer gets both from somebody else, and somebody pulls the plug, it has to
have the old ones or the new ones. This kills the real programs right before each file
operation, one after the other, and then does what people do next: start the hub again,
ask it something, get its data on another computer, try again, open the backups.
The same while a computer turns its own password on or off, or restores a backup from
when it had another one.

    sudo apt-get install strace
    cargo build -p treeline-cli
    python3 scripts/stop_anywhere.py

Only on Linux. It works in a folder that's thrown away, never in the real ~/.treeline.
"""

import argparse
import collections
import datetime as dt
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import traceback
import zipfile
from concurrent.futures import ThreadPoolExecutor
from types import SimpleNamespace

import household
from household import Hub, Place

ONE, TWO = "correct horse", "battery staple"
# From what, to what. "again" is the same password, but it gives another key.
CHANGES = {
    "on": (None, ONE), "off": (ONE, None), "again": (ONE, ONE), "other": (ONE, TWO),
    "only data": (ONE, "same"), "never any": (None, None),
}
# What changes which files there are: stop at each. And what changes what's in them:
# that's hundreds of times, so stop at some.
NAMES = ["rename", "renameat", "renameat2", "unlink", "unlinkat", "link", "linkat", "fsync", "fdatasync", "mkdir",
         "mkdirat", "chmod", "fchmod"]
CONTENTS = ["openat", "write", "pwrite64", "ftruncate", "close", "flock"]


class Wrong(Exception):
    pass


def world(folder, tl, hub_tl):
    """A hub and two computers, the way household.py has them."""
    os.makedirs(os.path.join(folder, "tmp"), exist_ok=True)
    clock = os.path.join(folder, "now")
    with open(clock, "w") as f:
        f.write(f"{dt.date.today()}T18:00:00Z")
    family = SimpleNamespace(PASSWORD=ONE, dir=folder, tmp=os.path.join(folder, "tmp"), clock=clock, note=lambda _: None)
    family.hub = Hub(family, "hub", "UTC", hub_tl)
    family.laptop, family.desktop = Place(family, "laptop", "UTC", tl), Place(family, "desktop", "UTC", tl)
    return family


def moved(template, folder, tl, hub_tl):
    """A copy of all of it, with a hub on a port of its own."""
    os.makedirs(folder)
    family = world(folder, tl, hub_tl)
    for name in ("hub", "laptop", "desktop"):
        shutil.copytree(os.path.join(template.dir, name), os.path.join(folder, name), dirs_exist_ok=True)
        getattr(family, name).env["TL_DB_PASSWORD"] = getattr(template, name).env["TL_DB_PASSWORD"]
    family.hub.access = template.hub.access
    return family


def point_to(family):
    """The computers have to find the hub where it is now."""
    for place in (family.laptop, family.desktop):
        path = os.path.join(place.dir, "hub.json")
        with open(path) as f:
            text = f.read()
        with open(path, "w") as f:
            f.write(re.sub(r"http://127\.0\.0\.1:\d+", family.hub.url, text))


def write(place, whose):
    """Something to recognize it by, and enough rows to take a moment."""
    place.tl("query", "--allow-writes", "CREATE OR REPLACE TABLE whose AS SELECT "
             f"'{whose}' AS name, i, md5(i::VARCHAR || '{whose}') AS x FROM range(20000) t(i)")


def whose(place):
    rows = json.loads(place.tl("query", "SELECT name, count(*), count(DISTINCT x) FROM whose GROUP BY 1", "--json"))["rows"]
    if len(rows) != 1 or rows[0][1:] != [20000, 20000]:
        raise Wrong(f"half of it: {rows}")
    return rows[0][0]


def password(place, what, value=None):
    place.env["TREELINE_PASSWORD"] = value or place.env["TL_DB_PASSWORD"]
    place.tl(what, "--json")
    del place.env["TREELINE_PASSWORD"]
    if value:
        place.env["TL_DB_PASSWORD"] = value


def prepare(folder, before, after, tl, hub_tl):
    """All three have the old data. The laptop has changed it, and maybe the password."""
    family = world(folder, tl, hub_tl)
    hub, laptop, desktop = family.hub, family.laptop, family.desktop
    hub.start()
    try:
        write(laptop, "old")
        if before:
            password(laptop, "encrypt", before)
        hub.sign_in()
        household.Family.link(family, laptop)
        laptop.tl("hub", "push", "--json")
        household.Family.link(family, desktop)
        desktop.tl("hub", "pull", "--json")
        assert [whose(p) for p in (hub, laptop, desktop)] == ["old"] * 3
    finally:
        stop(hub)
    if after != "same":
        if before:
            password(laptop, "decrypt")
        if after:
            password(laptop, "encrypt", after)
    write(laptop, "new")
    assert whose(laptop) == "new"
    return family


def stop(hub):
    hub.server.kill()
    hub.server.wait()


def opens(place, passwords):
    """Whose data it is, with whichever password somebody has for it."""
    errors = []
    for one in passwords:
        place.env["TL_DB_PASSWORD"] = one
        try:
            return whose(place)
        except (household.Wrong, Wrong) as e:
            errors.append(str(e)[-300:])
    about = os.path.exists(os.path.join(place.dir, "encryption.json"))
    locked = household.is_locked(os.path.join(place.dir, "treeline.duckdb"))
    raise Wrong(f"THE {place.name.upper()}'S DATA CAN'T BE OPENED (database {'with' if locked else 'without'} a password, "
                f"{'with' if about else 'without'} encryption.json): {errors}")


def check_backups(place, passwords):
    folder = os.path.join(place.dir, "backups")
    names = [n for n in (os.listdir(folder) if os.path.isdir(folder) else []) if n.endswith(".zip")]
    for name in names:
        with tempfile.TemporaryDirectory(dir=place.family.tmp) as there:
            with zipfile.ZipFile(os.path.join(folder, name)) as z:
                z.extractall(there)
            backup = SimpleNamespace(dir=there, name=f"{place.name}'s backup", family=place.family,
                                     env={**place.env, "TREELINE_DIR": there, "HOME": there}, tl_path=place.tl_path)
            backup.program = lambda *a: Place.program(backup, *a)
            backup.tl = lambda *a: Place.tl(backup, *a)
            opens(backup, passwords)
    return len(names)


def strace(call, at, log, target):
    # It counts each kind of call by itself, and in each thread by itself.
    kill = ["-e", f"inject={call}:signal=KILL:when={at}"] if at else []
    return ["strace", "-f", "-y", "-o", log, "-e", "trace=" + ",".join(NAMES + CONTENTS), *kill, *target]


def count(log):
    """How often the busiest thread made each kind of call."""
    with open(log, errors="replace") as f:
        calls = collections.Counter(tuple(line.split("(")[0].split()) for line in f if "(" in line and "resumed>" not in line)
    found = {}
    for (*_, call), times in calls.items():
        if call in NAMES + CONTENTS:
            found[call] = max(times, found.get(call, 0))
    return found


def last_call(log):
    """What it was about to do, like "rename treeline.duckdb.incoming treeline.duckdb"."""
    with open(log, errors="replace") as f:
        lines = [line for line in f if "(" in line and "+++" not in line and "---" not in line]
    if not lines:
        return "?"
    call = lines[-1].split(None, 1)[1]
    names = [os.path.basename(path.rstrip("/")) for path in re.findall(r'["<](/[^">]*)[">]', call)]
    # Leave out what's different every time.
    names = [re.sub(r"\d{4}-\d\d-\d\dT[\d-]+", "<time>", re.sub(r"(\.saving-|\.unfinished-|\.tmp)\w+", r"\1*", n)) for n in names]
    return " ".join([call.split("(")[0], *names])


def not_tried(change, wheres):
    """The moments that matter most. If it was never stopped there, this didn't test much."""
    before, after = CHANGES[change]
    needed = [r"rename.* treeline\.duckdb$", r"unlink.* encryption\.json\.incoming$"]
    if after and after != "same":
        needed.append(r"rename.* encryption\.json$")
    if before and not after:
        needed.append(r"unlink.* encryption\.json$")
    return [n for n in needed if not any(re.match(n, where) for where in wheres)]


def push_and_kill(family, call, at, log):
    """The laptop sends its data, and the hub is killed at this step."""
    hub, laptop = family.hub, family.laptop
    hub.start()
    point_to(family)
    tracer = subprocess.Popen(["sudo", *strace(call, at, log, ["-p", str(hub.server.pid)])],
                              stderr=subprocess.PIPE, stdout=subprocess.DEVNULL, text=True)
    for line in tracer.stderr:
        if "attached" in line:
            break
    else:
        raise Wrong("strace didn't start")
    try:
        laptop.tl("hub", "push", "--json")
    except household.Wrong:
        pass
    time.sleep(0.1)
    killed = hub.server.poll() is not None
    stop(hub)
    tracer.stderr.close()
    tracer.wait()
    subprocess.run(["sudo", "chown", str(os.getuid()), log], check=True)
    return killed


def after_push(family, before, after):
    """What everybody finds and does next."""
    hub, laptop, desktop = family.hub, family.laptop, family.desktop
    passwords = list(dict.fromkeys(p for p in (before, after, ONE) if p not in (None, "same")))
    hub.start()
    try:
        found = opens(hub, passwords)
        # The one that's set there has to be the one of its data. If that changed, it's restarted.
        stop(hub)
        hub.start()
        if (asked := hub.tool("query", sql="SELECT DISTINCT name FROM whose")["rows"]) != [[found]]:
            raise Wrong(f"the AI sees {asked}, and `tl` sees {found}")
        point_to(family)
        desktop.env["TL_DB_PASSWORD"] = before if before else ONE
        desktop.tl("hub", "pull", "--json")
        if (got := opens(desktop, passwords)) != found:
            raise Wrong(f"the hub has {found}, but the desktop got {got}")
        said = json.loads(laptop.tl("hub", "push", "--json"))["status"]
        if opens(hub, passwords) != "new" or opens(laptop, [laptop.env["TL_DB_PASSWORD"]]) != "new":
            raise Wrong(f"the second push said {said}, but the hub doesn't have it")
        check_backups(hub, passwords)
        check_backups(desktop, passwords)
    finally:
        stop(hub)
    return found


def pull_and_kill(family, call, at, log):
    """The desktop gets the hub's data, and is killed at this step."""
    hub, laptop, desktop = family.hub, family.laptop, family.desktop
    hub.start()
    point_to(family)
    try:
        laptop.tl("hub", "push", "--json")
        done = subprocess.run(strace(call, at, log, [desktop.tl_path, "hub", "pull", "--json"]), env=desktop.env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    finally:
        stop(hub)
    return done.returncode in (-signal.SIGKILL, 128 + signal.SIGKILL)


def after_pull(family, before, after):
    passwords = list(dict.fromkeys(p for p in (before, after, ONE) if p not in (None, "same")))
    found = opens(family.desktop, passwords)
    check_backups(family.desktop, passwords)
    family.hub.start()
    try:
        point_to(family)
        family.desktop.tl("hub", "pull", "--json")
    finally:
        stop(family.hub)
    if opens(family.desktop, passwords) != "new":
        raise Wrong("getting it again didn't get it")
    check_backups(family.desktop, passwords)
    return found


def change_and_kill(family, call, at, log):
    """The desktop turns its password on or off, and is killed at this step."""
    desktop = family.desktop
    what = "decrypt" if desktop.lock else "encrypt"
    # The first time, it also downloads what DuckDB needs for passwords. That would be
    # counted too, and then it's never stopped at some of what matters.
    shutil.copytree(os.path.join(family.laptop.dir, ".duckdb"), os.path.join(desktop.dir, ".duckdb"), dirs_exist_ok=True)
    done = subprocess.run(strace(call, at, log, [desktop.tl_path, what, "--json"]), stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, env={**desktop.env, "TREELINE_PASSWORD": ONE})
    return done.returncode in (-signal.SIGKILL, 128 + signal.SIGKILL)


def after_change(family, before, after):
    """It has all its data, with or without the password, and everything still works."""
    hub, desktop = family.hub, family.desktop
    if (found := opens(desktop, [ONE])) != "old":
        raise Wrong(f"the desktop has {found}")
    locked = bool(desktop.lock)
    if locked != household.is_locked(os.path.join(desktop.dir, "treeline.duckdb")):
        raise Wrong(f"encryption.json says {locked}, and the database doesn't")
    if left := [n for n in os.listdir(desktop.dir) if n.endswith(".incoming")]:
        raise Wrong(f"{left} is still there")
    check_backups(desktop, [ONE])
    # Go on in both directions, and tell the hub.
    write(desktop, "new")
    for what in ["decrypt", "encrypt"] if locked else ["encrypt", "decrypt"]:
        password(desktop, what)
        if opens(desktop, [ONE]) != "new":
            raise Wrong(f"{what}ing after that lost something")
    hub.start()
    try:
        point_to(family)
        said = json.loads(desktop.tl("hub", "push", "--json"))["status"]
        if opens(hub, [ONE]) != "new" or opens(desktop, [ONE]) != "new":
            raise Wrong(f"the push said {said}, but the hub doesn't have it")
    finally:
        stop(hub)
    check_backups(desktop, [ONE])
    return "a password" if locked else "no password"


def restore_and_kill(family, call, at, log):
    """The desktop restores a backup with the laptop's data, and is killed at this step."""
    laptop, desktop = family.laptop, family.desktop
    name = json.loads(laptop.tl("backup", "create", "--json"))["name"]
    os.makedirs(os.path.join(desktop.dir, "backups"), exist_ok=True)
    shutil.copy(os.path.join(laptop.dir, "backups", name), os.path.join(desktop.dir, "backups", "this-one.zip"))
    done = subprocess.run(strace(call, at, log, [desktop.tl_path, *RESTORE]), env=desktop.env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    return done.returncode in (-signal.SIGKILL, 128 + signal.SIGKILL)


RESTORE = ["backup", "restore", "this-one.zip", "--force", "--json"]


def after_restore(family, before, after):
    desktop = family.desktop
    passwords = list(dict.fromkeys(p for p in (before, after, ONE) if p not in (None, "same")))
    found = opens(desktop, passwords)
    if left := [n for n in os.listdir(desktop.dir) if n.endswith(".incoming")]:
        raise Wrong(f"{left} is still there")
    with open(os.path.join(desktop.dir, "hub.json")) as f:
        if found == "new" and not json.load(f).get("restored"):
            raise Wrong("it doesn't know that a backup was restored, so the next sync deletes what isn't in it")
    check_backups(desktop, passwords)
    desktop.tl(*RESTORE)
    if opens(desktop, passwords) != "new":
        raise Wrong("restoring it again didn't restore it")
    check_backups(desktop, passwords)
    return found


def main():
    built = os.path.join(household.ROOT, "target", "debug")
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--tl", default=os.path.join(built, "tl"))
    p.add_argument("--hub-tl", help="another version for the hub")
    p.add_argument("--only", nargs="*", default=list(CHANGES), choices=list(CHANGES))
    p.add_argument("--who", nargs="*", default=["hub", "computer"], choices=["hub", "computer", "itself", "backup"],
                   help="the hub or a computer getting other data, or a computer changing its own password (on or off), "
                        "or restoring a backup")
    p.add_argument("--some", type=int, default=40, help="at how many of the reads and writes to stop")
    p.add_argument("--jobs", type=int, default=4)
    args = p.parse_args()
    root = tempfile.mkdtemp(prefix="stop-anywhere-")
    tl = shutil.copy(args.tl, os.path.join(root, "tl"))
    hub_tl = shutil.copy(args.hub_tl, os.path.join(root, "hub-tl")) if args.hub_tl else tl
    ways = {"hub": (push_and_kill, after_push), "computer": (pull_and_kill, after_pull),
            "itself": (change_and_kill, after_change), "backup": (restore_and_kill, after_restore)}
    results = []

    def one(template, change, who, call, at):
        before, after = CHANGES[change]
        kill, then = ways[who]
        name = f"{change}-{who}-{call}-{at}".replace(" ", "-")
        folder, log = os.path.join(root, name), os.path.join(root, name + ".log")
        family = moved(template, folder, tl, hub_tl)
        try:
            killed = kill(family, call, at, log)
            where = last_call(log) if killed else "wasn't stopped"
            try:
                found, wrong = then(family, before, after), None
            except (Wrong, household.Wrong) as e:
                found, wrong = "?", str(e)
        except Exception:
            killed, where, found, wrong = False, "?", "?", traceback.format_exc()
        results.append((change, who, killed, found, wrong, where))
        print(f"password {change}, {who} stopped at {call} {at}: {'WRONG' if wrong else 'fine, ' + found}  [{where}]"
              + (f"\n  {wrong}" if wrong else ""), flush=True)
        shutil.rmtree(folder, ignore_errors=True)
        return count(log)

    with ThreadPoolExecutor(args.jobs) as pool:
        templates = {c: pool.submit(prepare, os.path.join(root, "template-" + c.replace(" ", "-")), *CHANGES[c], tl, hub_tl)
                     for c in args.only}
        first = [(c, who, pool.submit(one, templates[c].result(), c, who, "nothing", 0)) for c in args.only for who in args.who]
        jobs = []
        for change, who, total in first:
            for call, times in sorted(total.result().items()):
                # One more than there are: it isn't always exactly the same.
                points = range(1, times + 2) if call in NAMES or times <= args.some else \
                    sorted({1 + round(i * (times - 1) / (args.some - 1)) for i in range(args.some)})
                print(f"password {change}, {who}: {times} times {call}, stopping at {len(points)}", flush=True)
                jobs += [pool.submit(one, templates[change].result(), change, who, call, at) for at in points]
        for job in jobs:
            job.result()
        # Now and then a file is removed once more or less, and then every step after it has
        # another number. So try again until it was stopped at all that matters.
        for change, who, total in first:
            for _ in range(5):
                missed = not_tried(change, [r[5] for r in results if r[:2] == (change, who)]) if not args.hub_tl else []
                again = [c for c in total.result() if any(c.startswith(n.split(".*")[0]) for n in missed)]
                for job in [pool.submit(one, templates[change].result(), change, who, call, at)
                            for call in again for at in range(1, total.result()[call] + 2)]:
                    job.result()

    print()
    for change in args.only:
        for who in args.who:
            these = [r for r in results if r[:2] == (change, who)]
            print(f"password {change}, {who}: stopped {sum(r[2] for r in these)} times, then it had "
                  f"{dict(collections.Counter(r[3] for r in these if r[2]))}, {sum(bool(r[4]) for r in these)} wrong")
            for (where, found), times in sorted(collections.Counter((r[5], r[3]) for r in these if r[2]).items()):
                print(f"  {times:3} times before: {where} → {found}")
            missed = not_tried(change, [r[5] for r in these]) if not args.hub_tl else []
            if missed:
                results.append((change, who, False, "?", f"never stopped at {missed}", "?"))
                print(f"  WRONG: never stopped before {missed}")
    wrong = sum(bool(r[4]) for r in results)
    print(f"\nstopped {sum(r[2] for r in results)} times, {wrong} wrong")
    shutil.rmtree(root, ignore_errors=True)
    sys.exit(1 if wrong else 0)


if __name__ == "__main__":
    main()
