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
from filelock import FileLock
from selenium import webdriver
from selenium.common.exceptions import NoSuchWindowException
from selenium.webdriver.remote.webdriver import WebDriver

# With `pytest -n 3`, each worker has its own app, on its own port.
WORKER = int(os.environ.get("PYTEST_XDIST_WORKER", "gw0")[2:])
WEBDRIVER_PORT = int(os.environ.get("TAURI_WEBDRIVER_PORT", "4445")) + WORKER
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
    "plan": PLUGINS_PARENT_DIR / "plugin-plan",
}

IS_WINDOWS = sys.platform == "win32"
CLI_KEYCHAIN = f"treeline-e2e-cli-{WORKER}"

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


def run_tl(treeline_dir: str, *args, env: dict | None = None):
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
        # Never the app's keychain entry: macOS would stop and ask permission.
        "TL_KEYCHAIN_SERVICE": CLI_KEYCHAIN,
        **(env or {}),
    }
    result = subprocess.run(
        [TL_BINARY, *args],
        env=env,
        capture_output=True,
        encoding="utf-8",
        timeout=120,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"tl {' '.join(args)} failed:\n{result.stderr}\n{result.stdout}"
        )
    return result.stdout


def build_plugin(plugin_dir: Path):
    """Only once in each run, also if several workers need it at the same time"""
    run = os.environ.get("PYTEST_XDIST_TESTRUNUID", str(os.getpid()))
    built = Path(tempfile.gettempdir()) / f"treeline-e2e-{run}-{plugin_dir.name}"
    with FileLock(f"{built}.lock"):
        if built.exists():
            return
        if not (plugin_dir / "node_modules").exists():
            print(f"  Installing deps for {plugin_dir.name}...")
            subprocess.run([NPM, "install"], cwd=plugin_dir, check=True, capture_output=True)
        print(f"  Building {plugin_dir.name}...")
        subprocess.run([NPM, "run", "build"], cwd=plugin_dir, check=True, capture_output=True)
        built.touch()


def seed_from_config(treeline_dir: str, seed: dict):
    """Seed a treeline directory based on a SEED config dict.

    Keys:
        accounts: list of {"file": "x.csv", "name": "...", "type": "..."}
        sql: list of SQL filenames in seeds/ directory
        plugins: list of plugin short names (e.g. "budget", "goals")
        imports: list of CSV filenames in seeds/ to leave in the imports folder
        first_run: True to start at the welcome screen
        settings: dict of app settings, such as {"lastSyncDate": "2026-04-05"}
    """
    print(f"Seeding data in {treeline_dir}...")

    # Initialize the database
    run_tl(treeline_dir, "status")
    print("  Initialized database")

    if not seed.get("first_run"):
        settings = {"app": {"hasCompletedOnboarding": True, **seed.get("settings", {})}}
        (Path(treeline_dir) / "settings.json").write_text(json.dumps(settings))

    for name in seed.get("imports", []):
        imports = Path(treeline_dir) / "imports"
        imports.mkdir(exist_ok=True)
        shutil.copy(SEEDS_DIR / name, imports / name)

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

        build_plugin(plugin_dir)
        run_tl(treeline_dir, "plugin", "install", str(plugin_dir))
        print(f"  Installed {plugin_name} from {plugin_dir.name}")


class App:
    """The running app and the Treeline folder it uses."""

    running: "App | None" = None

    def __init__(self, treeline_dir: str):
        self.dir = Path(treeline_dir)
        self.keychain = f"treeline-e2e-{os.getpid()}"
        self.proc = None
        self.driver: WebDriver | None = None

    def settings(self) -> dict:
        """What's in settings.json. On Windows, it can't be read while the app replaces it."""
        for _ in range(50):
            try:
                return json.loads((self.dir / "settings.json").read_text())
            except PermissionError:
                time.sleep(0.1)
        raise TimeoutError("settings.json can't be read")

    def start(self):
        App.running = self
        env = {
            **os.environ,
            "TREELINE_DIR": str(self.dir),
            "TREELINE_DISABLE_UPDATE_CHECKS": "1",
            "TL_KEYCHAIN_SERVICE": self.keychain,
            "TAURI_WEBDRIVER_PORT": str(WEBDRIVER_PORT),
            # On Windows, the browser process of an app that was just killed keeps this folder
            # a little longer. An app that gets the same one then never has a window.
            "WEBVIEW2_USER_DATA_FOLDER": tempfile.mkdtemp(prefix="webview-", dir=self.dir.parent),
        }
        binary = os.environ.get("TAURI_E2E_BINARY")
        if binary:
            self.proc = subprocess.Popen([binary], env=env, start_new_session=True)
        elif os.environ.get("TAURI_E2E_DEV") == "1":
            self.proc = subprocess.Popen(
                [NPX, "tauri", "dev", "--features", "e2e-testing"],
                cwd=DESKTOP_DIR,
                env=env,
                start_new_session=True,
            )
        else:
            pytest.exit("Set TAURI_E2E_BINARY or TAURI_E2E_DEV=1.", returncode=1)

        wait_for_webdriver(timeout=120)
        deadline = time.time() + 60
        while not self.driver:
            try:
                self.driver = webdriver.Remote(
                    command_executor=WEBDRIVER_URL, options=webdriver.ChromeOptions()
                )
            except NoSuchWindowException:  # The window comes a moment later
                if time.time() > deadline:
                    raise
                time.sleep(0.5)

    def stop(self):
        if self.driver:
            try:
                self.driver.quit()
            except Exception:
                pass  # The app may already be gone
            self.driver = None
        if self.proc:
            stop_app(self.proc.pid)
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                stop_app(self.proc.pid, force=True)
                self.proc.wait(timeout=10)
            self.proc = None

    def restart(self):
        self.stop()
        self.start()

    def tl(self, *args) -> str:
        return run_tl(str(self.dir), *args)

    def query(self, sql: str) -> list:
        """What's really in the database, read by the CLI rather than the app."""
        return json.loads(run_tl(str(self.dir), "query", sql, "--json"))["rows"]

    def forget_keys(self):
        """Remove what the app and run_tl saved to the Mac's keychain."""
        if sys.platform != "darwin":
            return
        for service in (self.keychain, CLI_KEYCHAIN):
            delete = ["security", "delete-generic-password", "-s", service]
            while subprocess.run(delete, capture_output=True).returncode == 0:
                pass


@pytest.fixture(scope="module")
def app(request):
    """The app, running on fresh data seeded from the test module's SEED."""
    # Named like the real folder: some app code looks for ".treeline" in paths.
    root = tempfile.mkdtemp(prefix="treeline-e2e-")
    treeline_dir = os.path.join(root, ".treeline")
    os.mkdir(treeline_dir)
    seed_from_config(treeline_dir, getattr(request.module, "SEED", {}))
    app = App(treeline_dir)
    try:
        app.start()
        yield app
    finally:
        app.stop()
        app.forget_keys()
        shutil.rmtree(root, ignore_errors=True)


@pytest.fixture
def driver(app) -> WebDriver:
    return app.driver


@pytest.hookimpl(hookwrapper=True)
def pytest_runtest_makereport(item, call):
    """What the app shows when a test fails, also if that's while it's being set up"""
    rep = (yield).get_result()
    if not rep.failed or rep.when == "teardown" or not App.running or not App.running.driver:
        return
    name = item.name.replace("[", "_").replace("]", "")
    try:
        SCREENSHOT_DIR.mkdir(exist_ok=True)
        App.running.driver.save_screenshot(str(SCREENSHOT_DIR / f"FAILED_{name}.png"))
        text = App.running.driver.execute_script("return document.body.innerText")
        rep.sections.append(("What the app shows", text[:3000]))
    except Exception as e:
        rep.sections.append(("What the app shows", f"Nothing: {e}"))
