import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import pytest
from selenium import webdriver
from selenium.webdriver.remote.webdriver import WebDriver

WEBDRIVER_PORT = int(os.environ.get("TAURI_WEBDRIVER_PORT", "4445"))
WEBDRIVER_URL = f"http://127.0.0.1:{WEBDRIVER_PORT}"
DESKTOP_DIR = Path(__file__).resolve().parent.parent
E2E_DIR = Path(__file__).resolve().parent
SEEDS_DIR = E2E_DIR / "seeds"
SCREENSHOT_DIR = E2E_DIR / "screenshots"

# Plugin sibling checkouts live next to the treeline repo by default;
# override via TAURI_E2E_PLUGINS_DIR (e.g. in CI where layout differs).
PLUGINS_PARENT_DIR = Path(
    os.environ.get("TAURI_E2E_PLUGINS_DIR", str(DESKTOP_DIR.parent.parent))
)

PLUGIN_DIRS = {
    "budget": PLUGINS_PARENT_DIR / "plugin-budget",
    "goals": PLUGINS_PARENT_DIR / "plugin-goals",
    "subscriptions": PLUGINS_PARENT_DIR / "plugin-subscriptions",
    "cashflow": PLUGINS_PARENT_DIR / "plugin-cashflow",
    "emergency-fund": PLUGINS_PARENT_DIR / "plugin-emergency-fund",
    "net-worth": PLUGINS_PARENT_DIR / "plugin-net-worth",
}

IS_WINDOWS = sys.platform == "win32"

# Find the tl CLI binary
TL_BINARY = os.environ.get(
    "TL_BINARY",
    str(DESKTOP_DIR.parent / "target" / "debug" / ("tl.exe" if IS_WINDOWS else "tl")),
)

# On Windows these are npm.cmd / npx.cmd, which subprocess won't find by bare name.
NPM = shutil.which("npm") or "npm"
NPX = shutil.which("npx") or "npx"


def stop_app(pid: int, force=False):
    """Stop the app and everything it started (`tauri dev` spawns children)."""
    if IS_WINDOWS:
        subprocess.run(["taskkill", "/PID", str(pid), "/T", "/F"], capture_output=True)
        return
    try:
        os.killpg(os.getpgid(pid), signal.SIGKILL if force else signal.SIGTERM)
    except ProcessLookupError:
        pass  # Already gone


def load_named_seed(name: str) -> dict:
    """Load a named seed config from seeds/<name>.json."""
    path = SEEDS_DIR / f"{name}.json"
    if not path.exists():
        available = sorted(p.stem for p in SEEDS_DIR.glob("*.json"))
        raise ValueError(f"Unknown seed '{name}'. Available: {', '.join(available)}")
    return json.loads(path.read_text())


def wait_for_webdriver(timeout=60):
    """Poll until the WebDriver server is ready."""
    import urllib.request
    import urllib.error

    start = time.time()
    while time.time() - start < timeout:
        try:
            urllib.request.urlopen(f"{WEBDRIVER_URL}/status", timeout=2)
            return True
        except (urllib.error.URLError, ConnectionError, OSError):
            time.sleep(1)
    raise TimeoutError(f"WebDriver not ready after {timeout}s")


def run_tl(treeline_dir: str, *args):
    """Run a tl CLI command against the given treeline directory."""
    if not Path(TL_BINARY).exists():
        raise RuntimeError(
            f"tl binary not found at {TL_BINARY}. Build it with `cargo build -p treeline-cli` "
            f"from the repo root, or set TL_BINARY."
        )
    env = {
        **os.environ,
        "TREELINE_DIR": treeline_dir,
        "TREELINE_DISABLE_UPDATE_CHECKS": "1",
    }
    result = subprocess.run(
        [TL_BINARY, *args],
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"tl {' '.join(args)} failed:\n{result.stderr}\n{result.stdout}"
        )
    return result.stdout


def seed_from_config(treeline_dir: str, seed: dict):
    """Seed a treeline directory based on a SEED config dict.

    Keys:
        accounts: list of {"file": "x.csv", "name": "...", "type": "..."}
        sql: list of SQL filenames in seeds/ directory
        plugins: list of plugin short names (e.g. "budget", "goals")
    """
    print(f"Seeding data in {treeline_dir}...")

    # Initialize the database
    run_tl(treeline_dir, "status")
    print("  Initialized database")

    # Skip onboarding and what's-new modals
    settings_path = Path(treeline_dir) / "settings.json"
    settings = {"app": {"hasCompletedOnboarding": True, "lastSeenVersion": "0.0.0-dev"}}
    settings_path.write_text(json.dumps(settings))

    # 1. Import CSV accounts
    for acct in seed.get("accounts", []):
        args = [
            "import", str(SEEDS_DIR / acct["file"]),
            "--account", acct["name"],
            "--create-if-not-exists",
        ]
        if "type" in acct:
            args += ["--account-type", acct["type"]]
        if "currency" in acct:
            args += ["--currency", acct["currency"]]
        run_tl(treeline_dir, *args)
        print(f"  Imported {acct['file']} → {acct['name']}")

    # 2. Run SQL seeds
    for sql_file in seed.get("sql", []):
        run_tl(treeline_dir, "query", "--allow-writes", "--file", str(SEEDS_DIR / sql_file))
        print(f"  Ran {sql_file}")

    # 3. Install plugins from sibling checkouts (no GitHub downloads)
    for plugin_name in seed.get("plugins", []):
        plugin_dir = PLUGIN_DIRS.get(plugin_name)
        if plugin_dir is None:
            raise ValueError(
                f"Unknown plugin: {plugin_name}. Add it to PLUGIN_DIRS in conftest.py."
            )
        if not plugin_dir.exists():
            raise RuntimeError(
                f"Plugin checkout missing: {plugin_dir}\n"
                f"E2E tests install plugins from sibling checkouts. "
                f"Clone treeline-money/plugin-{plugin_name} alongside the treeline repo."
            )

        if not (plugin_dir / "node_modules").exists():
            print(f"  Installing deps for {plugin_name}...")
            subprocess.run(
                [NPM, "install"], cwd=plugin_dir, check=True, capture_output=True
            )

        print(f"  Building {plugin_name}...")
        subprocess.run(
            [NPM, "run", "build"], cwd=plugin_dir, check=True, capture_output=True
        )
        run_tl(treeline_dir, "plugin", "install", str(plugin_dir))
        print(f"  Installed {plugin_name} from {plugin_dir.name}")


def get_seed_config(session):
    """Collect SEED config from test modules in this session."""
    for item in session.items:
        module = item.module
        if hasattr(module, "SEED"):
            return module.SEED
    return {}


@pytest.fixture(scope="session")
def treeline_dir(request):
    """Create and seed a temporary treeline directory."""
    seed = get_seed_config(request.session)
    tmpdir = tempfile.mkdtemp(prefix="treeline-e2e-")
    if seed:
        seed_from_config(tmpdir, seed)
    else:
        # Minimal init even without seed
        run_tl(tmpdir, "status")
        settings_path = Path(tmpdir) / "settings.json"
        settings = {"app": {"hasCompletedOnboarding": True, "lastSeenVersion": "0.0.0-dev"}}
        settings_path.write_text(json.dumps(settings))
    yield tmpdir
    shutil.rmtree(tmpdir, ignore_errors=True)


@pytest.fixture(scope="session")
def app_process(treeline_dir):
    """Launch the Tauri app with the seeded test data."""
    binary = os.environ.get("TAURI_E2E_BINARY")
    use_dev = os.environ.get("TAURI_E2E_DEV") == "1"

    env = {
        **os.environ,
        "TREELINE_DIR": treeline_dir,
        "TREELINE_DISABLE_UPDATE_CHECKS": "1",
    }

    if not binary and not use_dev:
        # Check if WebDriver is already running (app launched externally)
        try:
            wait_for_webdriver(timeout=3)
            yield None  # Already running
            return
        except TimeoutError:
            pass
        pytest.exit(
            "No app running. Set TAURI_E2E_BINARY or TAURI_E2E_DEV=1, "
            "or launch the app with e2e-testing feature first.",
            returncode=1,
        )

    if binary:
        proc = subprocess.Popen([binary], env=env, start_new_session=True)
    else:
        proc = subprocess.Popen(
            [NPX, "tauri", "dev", "--features", "e2e-testing"],
            cwd=DESKTOP_DIR,
            env=env,
            start_new_session=True,
        )

    wait_for_webdriver()
    yield proc
    # Give the app a moment to finish gracefully
    time.sleep(5)
    stop_app(proc.pid)
    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired:
        stop_app(proc.pid, force=True)


@pytest.fixture(scope="session")
def driver(app_process) -> WebDriver:
    """Create a Selenium WebDriver connected to the Tauri app."""
    options = webdriver.ChromeOptions()
    drv = webdriver.Remote(command_executor=WEBDRIVER_URL, options=options)
    drv.implicitly_wait(5)
    yield drv
    drv.quit()


@pytest.fixture(autouse=True)
def _screenshot_on_failure(request, driver):
    """Automatically save a screenshot when a test fails."""
    yield
    if hasattr(request.node, "rep_call") and request.node.rep_call.failed:
        SCREENSHOT_DIR.mkdir(exist_ok=True)
        name = request.node.name.replace("[", "_").replace("]", "")
        driver.save_screenshot(str(SCREENSHOT_DIR / f"FAILED_{name}.png"))


@pytest.hookimpl(tryfirst=True, hookwrapper=True)
def pytest_runtest_makereport(item, call):
    """Attach test result to the request node for screenshot-on-failure."""
    outcome = yield
    rep = outcome.get_result()
    setattr(item, f"rep_{rep.when}", rep)
