#!/usr/bin/env python3
"""Cut off a save at every point, also halfway through a write, and when the power goes off.

Records everything the real program writes while it saves something. Then it makes the
folder again the way it would be if that had stopped at some point:
- Somebody kills the program: everything up to there was written, and the last write
  maybe only halfway.
- The power goes off: of everything that DuckDB and Treeline didn't wait for yet, any part
  can be there, in pieces of 4 KB.
Whatever is there then has to open, with everything from before the save or from after it,
and it has to be possible to go on. See core/src/adapters/undo.rs.

    sudo apt-get install strace
    cargo build -p treeline-cli
    python3 scripts/cut_off.py

Only on Linux. It works in a folder that's thrown away, never in the real ~/.treeline.
"""

import argparse
import collections
import json
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

import household
from stop_anywhere import ONE, password, world

PAGE = 4096
CALLS = ("openat,creat,write,pwrite64,writev,pwritev,ftruncate,fallocate,fsync,fdatasync,rename,renameat,renameat2,"
         "unlink,unlinkat,link,linkat,lseek,copy_file_range,sendfile")


def rows(start, count):
    return ("INSERT INTO sys_transactions (transaction_id, account_id, amount, description, transaction_date, posted_date, sf_id) "
            f"SELECT uuid(), account_id, i, 'Shop ' || i, '2026-01-01', '2026-01-01', 'sf' || i "
            f"FROM (SELECT min(account_id) AS account_id FROM sys_accounts), range({start}, {start + count}) r(i)")


SAVES = {
    "one": ["query", "--allow-writes", rows(500_000, 1)],
    "edit": ["query", "--allow-writes", "UPDATE sys_transactions SET tags = ['food'] WHERE amount % 50 = 1"],
    "table": ["query", "--allow-writes", "CREATE TABLE more AS SELECT i, md5(i::VARCHAR) AS x FROM range(3000) t(i)"],
    "delete": ["query", "--allow-writes", "DELETE FROM sys_transactions WHERE amount % 3 = 1"],
    "large": ["query", "--allow-writes", rows(600_000, 150_000)],
    "compact": ["compact"],
}
EVERYTHING = ("SELECT (SELECT count(*) || ' ' || coalesce(bit_xor(hash(t)), 0) FROM sys_transactions t), "
              "(SELECT count(*) || ' ' || coalesce(bit_xor(hash(a)), 0) FROM sys_accounts a), "
              "(SELECT count(*) || ' ' || coalesce(bit_xor(hash(m)), 0) FROM sys_migrations m), "
              "(SELECT count(*) || ' ' || bit_xor(hash(table_name, column_name)) FROM duckdb_columns() WHERE NOT internal)")


def contents(place):
    return json.loads(place.tl("query", EVERYTHING, "--json"))["rows"][0]


def text(quoted):
    """strace -xx writes every byte as \\x41."""
    return bytes.fromhex(quoted.replace("\\x", "")) if "\\x" in quoted else quoted.encode()


def matters(path):
    """Not DuckDB's extensions, or plugins"""
    return "/.duckdb/" not in path and "/plugins/" not in path


def record(place, command, log):
    """Everything it does to files in its folder, in this order."""
    subprocess.run(["strace", "-f", "-y", "-xx", "-s", "10000000", "-o", log, "-e", "trace=" + CALLS, place.tl_path, *command],
                   env=place.env, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    done, position, size = [], {}, {}
    inside = lambda path: path == place.dir or path.startswith(place.dir + "/") and matters(path)
    with open(log, errors="replace") as f:
        for line in f:
            call = re.match(r"\d+\s+(\w+)\((.*)", line)
            if not call or " = -1 " in line[-200:]:
                continue
            name, args = call.groups()
            strings = [text(s).decode(errors="replace") for s in re.findall(r'"([^"]*)"', args[:4000])]
            fd = re.match(r"\d+<([^>]*)>", args)
            path = text(fd.group(1)).decode() if fd else None
            if name in ("openat", "creat"):
                path = strings[0]
                if inside(path) and "O_DIRECTORY" not in args:
                    if "O_CREAT" in args and "O_TRUNC" in args or "O_EXCL" in args:
                        done.append(("empty", path))
                        size[path] = 0
                    elif "O_CREAT" in args:
                        done.append(("create", path))
                    position[path] = None if "O_APPEND" in args else 0
            elif name.startswith("rename"):
                if inside(strings[-1]):
                    done.append(("rename", strings[0], strings[-1]))
                    position[strings[-1]] = position.get(strings[0])
            elif name.startswith("unlink"):
                if inside(strings[0]):
                    done.append(("remove", strings[0]))
            elif path is None or not inside(path):
                continue
            elif name in ("fsync", "fdatasync"):
                done.append(("sync", path))
            elif name == "ftruncate":
                done.append(("length", path, int(re.search(r", (\d+)", args).group(1))))
            elif name == "lseek":
                if (at := re.search(r"SEEK_\w+\)\s*= (\d+)", args)) and position.get(path) is not None:
                    position[path] = int(at.group(1))
            elif name in ("write", "pwrite64"):
                data = text(re.search(r'"([^"]*)"', args).group(1))
                rest = args[args.index('"', args.index('"') + 1) + 1:]
                numbers = re.findall(r"\d+", rest.split(")")[0].split("<unfinished")[0])
                assert int(numbers[0]) == len(data), f"{name}: {numbers[0]} bytes, but {len(data)} were recorded"
                at = int(numbers[1]) if name == "pwrite64" else position.get(path)
                done.append(("write", path, at, data))
                if name == "write" and at is not None:
                    position[path] = at + len(data)
            else:
                raise SystemExit(f"{name} isn't known here: {args[:200]}")
    return done


class Folder:
    """The files, and what happens to them."""

    def __init__(self, files):
        self.files = {path: bytearray(data) for path, data in files.items()}

    def do(self, step):
        kind, path, *more = step
        if kind == "empty":
            self.files[path] = bytearray()
        elif kind == "create":
            self.files.setdefault(path, bytearray())
        elif kind == "rename":
            if path in self.files:
                self.files[more[0]] = self.files.pop(path)
        elif kind == "remove":
            self.files.pop(path, None)
        elif kind == "length" and path in self.files:
            file = self.files[path]
            del file[more[0]:]
            file.extend(bytes(more[0] - len(file)))
        elif kind == "write" and path in self.files:
            file, (at, data) = self.files[path], more
            at = len(file) if at is None else at
            file.extend(bytes(max(0, at - len(file))))
            file[at:at + len(data)] = data


def read_all(folder):
    files = {}
    for there, _, names in os.walk(folder):
        for name in names:
            path = os.path.join(there, name)
            if os.path.isfile(path) and matters(path):
                with open(path, "rb") as f:
                    files[path] = f.read()
    return files


def halfway(step, chance):
    """This write, up to some page."""
    _, path, at, data = step
    start = at or 0
    pages = [p for p in range(start - start % PAGE + PAGE, start + len(data), PAGE)]
    return ("write", path, at, data[:chance.choice(pages) - start]) if pages else None


def chosen(steps, chance, some):
    """Where to cut it off: everywhere, except that a large save can write to its .wal thousands of times."""
    log = [i for i, step in enumerate(steps) if step[0] == "write" and step[1].endswith(".wal")]
    left_out = set(log) - set(chance.sample(log, min(some, len(log))))
    return [i for i in range(len(steps)) if i not in left_out]


def killed(before, steps, points, chance, tries):
    """The folder after somebody killed it: (what it was doing, the files)."""
    folder, points = Folder(before), set(points)
    for i, step in enumerate(steps):
        if step[0] == "sync" or i not in points:
            folder.do(step)
            continue
        name = f"{i} {step[0]} {os.path.basename(step[1])}"
        if step[0] == "write":
            seen = set()
            for _ in range(tries):
                half = halfway(step, chance)
                if half and len(half[3]) not in seen:
                    seen.add(len(half[3]))
                    there = Folder(folder.files)
                    there.do(half)
                    yield f"halfway through {name} at {step[2]}", there.files
        folder.do(step)
        yield f"after {name}", folder.files


def without_power(before, steps, points, chance, tries):
    """The folder after the power went off."""
    for i in [point + 1 for point in points]:
        for _ in range(tries):
            # What they waited for is there. That also goes for names, if it was the folder.
            waited = {path: j for j, (kind, path, *_) in enumerate(steps[:i]) if kind == "sync"}
            folder_synced = max([j for path, j in waited.items() if os.path.isdir(path)], default=-1)
            names_until = chance.randint(folder_synced + 1, i)
            folder = Folder(before)
            for j, step in enumerate(steps[:i]):
                kind, path = step[:2]
                if kind == "sync":
                    continue
                if kind != "write":
                    # Names change in this order. Something that's not there anymore isn't written.
                    if j < names_until or (kind in ("empty", "create") and chance.random() < 0.5):
                        folder.do(step)
                    continue
                if j < waited.get(path, -1):
                    folder.do(step)
                    continue
                _, _, at, data = step
                if path not in folder.files:
                    continue
                start = len(folder.files[path]) if at is None else at
                end = start + len(data)
                for page in range(start - start % PAGE, end, PAGE):
                    if chance.random() < 0.5:
                        one = slice(max(page, start) - start, min(page + PAGE, end) - start)
                        folder.do(("write", path, max(page, start), data[one]))
            yield f"power off after {i} of {len(steps)}", folder.files


def main():
    p = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    p.add_argument("--tl", default=os.path.join(household.ROOT, "target", "debug", "tl"))
    p.add_argument("--only", nargs="*", default=list(SAVES), choices=list(SAVES))
    p.add_argument("--password", choices=["with", "without", "both"], default="both")
    p.add_argument("--tries", type=int, default=2, help="how many ways to cut off each write, and to lose power at each point")
    p.add_argument("--some", type=int, default=20, help="at how many of the writes to the .wal file to cut it off")
    p.add_argument("--seed", type=int, default=random.randrange(10**6))
    p.add_argument("--jobs", type=int, default=os.cpu_count() or 4)
    args = p.parse_args()
    root = tempfile.mkdtemp(prefix="cut-off-")
    tl = shutil.copy(args.tl, os.path.join(root, "tl"))
    print(f"--seed {args.seed}")
    wrong, total = 0, 0

    def check(what, there, allowed, encrypted, name):
        """Whether it opens, and what's in it. Then save something, and look again."""
        family = world(os.path.join(root, name), tl, tl)
        place = family.laptop
        if encrypted:
            place.env["TL_DB_PASSWORD"] = ONE
        os.symlink(template_extensions, os.path.join(place.dir, ".duckdb"))
        for path, data in there.items():
            path = os.path.join(place.dir, os.path.relpath(path, original))
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "wb") as f:
                f.write(data)
        try:
            found = contents(place)
            if found not in allowed.values():
                return what, f"something else is in there: {found}, and not one of {allowed}"
            place.tl("query", "--allow-writes", "CREATE TABLE went_on AS SELECT 1 AS i")
            if contents(place)[:3] != found[:3]:
                return what, "saving something after that changed something else"
            place.tl("query", "--allow-writes", rows(900_000, 2))
            if contents(place)[0].split()[0] != str(int(found[0].split()[0]) + 2):
                return what, "saving something after that didn't work"
            return what, None if found == allowed["before"] else ""
        except household.Wrong as e:
            return what, str(e)[-600:]
        finally:
            shutil.rmtree(family.dir, ignore_errors=True)

    for encrypted in {"with": [True], "without": [False], "both": [False, True]}[args.password]:
        for save in args.only:
            chance = random.Random(f"{args.seed} {save} {encrypted}")
            family = world(os.path.join(root, f"{save}-{encrypted}"), tl, tl)
            place = family.laptop
            original = place.dir
            place.tl("query", "--allow-writes", "INSERT INTO sys_accounts (account_id, name) VALUES (uuid(), 'Checking')")
            place.tl("query", "--allow-writes", rows(0, 4000))
            if encrypted:
                password(place, "encrypt", ONE)
            for i in range(3):
                place.tl("query", "--allow-writes", rows(10_000 + 10 * i, 3))
            template_extensions = os.path.join(place.dir, ".duckdb")
            os.makedirs(template_extensions, exist_ok=True)
            before, was = read_all(place.dir), contents(place)
            assert read_all(place.dir) == before, "reading changed something"
            steps = record(place, SAVES[save], os.path.join(root, "log"))
            after, now = read_all(place.dir), contents(place)
            # Whether it was all recorded: doing the same again gives the same files.
            again = Folder(before)
            for step in steps:
                again.do(step)
            for path in {*again.files, *after}:
                assert bytes(again.files.get(path, b"-")) == after.get(path, b"-"), f"{path} isn't the same after doing it again"
            assert save == "compact" or was != now

            allowed = {"before": was, "after": now}
            results = []
            with ThreadPoolExecutor(args.jobs) as pool:
                jobs, n = collections.deque(), 0
                for way in (killed, without_power):
                    for what, files in way(before, steps, chosen(steps, chance, args.some), chance, args.tries):
                        there = {path: bytes(data) for path, data in files.items()}
                        jobs.append(pool.submit(check, what, there, allowed, encrypted, f"try-{n}"))
                        n += 1
                        while len(jobs) > 2 * args.jobs:
                            results.append(jobs.popleft().result())
                results += [job.result() for job in jobs]
            bad = [r for r in results if r[1]]
            total, wrong = total + len(results), wrong + len(bad)
            old = sum(r[1] is None for r in results)
            half = sum(r[0].startswith("halfway") for r in results)
            off = sum(r[0].startswith("power") for r in results)
            print(f"{save}, {'with' if encrypted else 'without'} a password: {len(steps)} steps, cut off {len(results)} times "
                  f"({half} halfway through a write, {off} without power): {old} had the old data, "
                  f"{len(results) - old - len(bad)} the new, {len(bad)} WRONG", flush=True)
            for what, problem in bad[:5]:
                print(f"  {what}: {problem}")
            shutil.rmtree(family.dir, ignore_errors=True)
    print(f"\ncut off {total} times, {wrong} wrong")
    shutil.rmtree(root, ignore_errors=True)
    sys.exit(1 if wrong else 0)


if __name__ == "__main__":
    main()
