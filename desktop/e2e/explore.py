"""
Drive the desktop app while working on how it looks: launch it once, then change
Svelte or CSS and run a few steps against the running app.

    uv run python explore.py launch
    uv run python explore.py do "navigate_to(d, 'accounts'); screenshot(d, 'accounts')"
    uv run python explore.py kill

`do` runs Python with everything from helpers.py, which the tests use too, so the
steps can go into a test as they are. `d` is the app. See the ui-dev skill.

The app's data is in ~/.treeline-e2e-sandbox. It's seeded on the first launch and
reused after that. `launch --fresh --seed <name>` starts over from
seeds/<name>.json (default, net-worth, multi-currency).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

from selenium import webdriver

import helpers
from conftest import (
    DESKTOP_DIR,
    NPX,
    WEBDRIVER_URL,
    load_named_seed,
    run_tl,
    seed_from_config,
    stop_app,
    wait_for_webdriver,
)

SANDBOX_DIR = Path(os.environ.get("TREELINE_EXPLORE_DIR", str(Path.home() / ".treeline-e2e-sandbox")))
PID_FILE = SANDBOX_DIR / ".explore.pid"
LOG_FILE = SANDBOX_DIR / ".explore.log"
SEEDED_MARKER = SANDBOX_DIR / ".seeded"  # contains the seed name


def webdriver_is_up() -> bool:
    import urllib.error
    import urllib.request

    try:
        urllib.request.urlopen(f"{WEBDRIVER_URL}/status", timeout=1)
        return True
    except (urllib.error.URLError, ConnectionError, OSError):
        return False


def wipe_sandbox() -> None:
    # Guard against a TREELINE_EXPLORE_DIR pointed at real data (e.g. ~/.treeline)
    if SANDBOX_DIR.resolve() == (Path.home() / ".treeline").resolve() or "e2e" not in SANDBOX_DIR.name:
        sys.exit(f"Refusing to wipe {SANDBOX_DIR}: directory name must contain 'e2e'.")
    shutil.rmtree(SANDBOX_DIR, ignore_errors=True)


def ensure_sandbox(seed_name: str | None, fresh: bool) -> None:
    if fresh:
        print(f"Wiping sandbox at {SANDBOX_DIR}...")
        wipe_sandbox()
    SANDBOX_DIR.mkdir(parents=True, exist_ok=True)
    if SEEDED_MARKER.exists():
        current = SEEDED_MARKER.read_text().strip() or "unknown (pre-named seeds)"
        if seed_name and seed_name != current:
            sys.exit(
                f"Sandbox is seeded with '{current}', not '{seed_name}'. "
                f"Use `launch --fresh --seed {seed_name}` to reseed."
            )
        print(f"Reusing sandbox (seed: {current})")
    else:
        name = seed_name or "default"
        print(f"Seeding sandbox at {SANDBOX_DIR} with '{name}'...")
        seed_from_config(str(SANDBOX_DIR), load_named_seed(name))
        SEEDED_MARKER.write_text(name)
    disable_demo_mode()


def disable_demo_mode() -> None:
    """Demo mode swaps in demo.duckdb, so checks would silently run against demo data."""
    settings_path = SANDBOX_DIR / "settings.json"
    if not settings_path.exists():
        return
    settings = json.loads(settings_path.read_text())
    if settings.get("app", {}).get("demoMode"):
        settings["app"]["demoMode"] = False
        settings_path.write_text(json.dumps(settings, indent=2))
        print("Note: demo mode was on in the sandbox — turned it off.")


def cmd_launch(args) -> None:
    if webdriver_is_up():
        print(f"App is already running (WebDriver responding on {WEBDRIVER_URL})")
        print("Run `explore.py kill` first if you want to restart.")
        return

    ensure_sandbox(args.seed, args.fresh)

    env = {
        **os.environ,
        "TREELINE_DIR": str(SANDBOX_DIR),
        "TREELINE_DISABLE_UPDATE_CHECKS": "1",
        # As for the tests: without optimizations, DuckDB is very slow.
        "CARGO_PROFILE_DEV_OPT_LEVEL": "1",
        "CARGO_PROFILE_DEV_DEBUG": "0",
    }

    log = open(LOG_FILE, "w")
    proc = subprocess.Popen(
        [NPX, "tauri", "dev", "--features", "e2e-testing"],
        cwd=DESKTOP_DIR,
        env=env,
        stdout=log,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    PID_FILE.write_text(str(proc.pid))

    print(f"Launching (PID {proc.pid}, logs at {LOG_FILE})...")
    try:
        wait_for_webdriver(timeout=300)
        print(f"Ready — WebDriver listening on {WEBDRIVER_URL}")
        print(f"Sandbox: {SANDBOX_DIR}")
    except TimeoutError:
        print("WebDriver did not come up in time — check logs", file=sys.stderr)
        sys.exit(1)


def cmd_kill(args) -> None:
    if not PID_FILE.exists():
        print("No PID file — nothing to kill.")
        return
    pid = int(PID_FILE.read_text().strip())
    stop_app(pid)
    time.sleep(2)
    stop_app(pid, force=True)
    PID_FILE.unlink(missing_ok=True)
    print("Killed.")


def cmd_status(args) -> None:
    up = webdriver_is_up()
    pid_exists = PID_FILE.exists()
    print(f"WebDriver: {'UP' if up else 'down'} ({WEBDRIVER_URL})")
    if pid_exists:
        print(f"PID file:  {PID_FILE.read_text().strip()}")
    print(f"Sandbox:   {SANDBOX_DIR}")
    seed = SEEDED_MARKER.read_text().strip() if SEEDED_MARKER.exists() else "not seeded"
    print(f"Seed:      {seed or 'unknown (pre-named seeds)'}")
    print(f"Logs:      {LOG_FILE}")


def cmd_do(args) -> None:
    if not webdriver_is_up():
        sys.exit("App isn't running. Launch it first: explore.py launch")
    d = webdriver.Remote(command_executor=WEBDRIVER_URL, options=webdriver.ChromeOptions())
    known = {
        **vars(helpers),
        "d": d,
        "js": d.execute_script,
        "tl": lambda *args: run_tl(str(SANDBOX_DIR), *args),
    }
    try:
        exec(args.steps or sys.stdin.read(), known)
    except Exception as e:
        helpers.screenshot(d, "do-failed")
        sys.exit(f"{type(e).__name__}: {str(e).splitlines()[0] if str(e) else ''}")
    finally:
        d.quit()


def main() -> None:
    parser = argparse.ArgumentParser(description="Drive the Treeline desktop app via WebDriver.")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_launch = sub.add_parser("launch", help="Start the app in the background (reuses sandbox)")
    p_launch.add_argument("--seed", help="Seed name from seeds/<name>.json (default: 'default' on first seed)")
    p_launch.add_argument("--fresh", action="store_true", help="Wipe the sandbox and reseed before launching")
    sub.add_parser("kill", help="Stop the running app")
    sub.add_parser("status", help="Show app + sandbox status")

    p_do = sub.add_parser("do", help="Run steps against the app, in Python")
    p_do.add_argument("steps", nargs="?", help="The steps. Read from stdin if left out")

    args = parser.parse_args()

    {"launch": cmd_launch, "kill": cmd_kill, "status": cmd_status, "do": cmd_do}[args.cmd](args)


if __name__ == "__main__":
    main()
