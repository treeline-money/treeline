"""`tl plugin new`, built with the SDK from this repo: does it work, also with several currencies?"""

import json
import re
import shutil
import subprocess

from selenium.webdriver.common.by import By

import plugin_data
from helpers import click, navigate_to, wait_for, wait_until

SDK = plugin_data.HERE.parents[1] / "sdk"


def npm(folder, *args):
    result = subprocess.run([shutil.which("npm"), *args], cwd=folder, capture_output=True, encoding="utf-8")
    assert result.returncode == 0, result.stdout + result.stderr
    return result.stdout


def said(driver):
    return re.sub(r"[   ]+", " ", driver.find_element(By.CSS_SELECTOR, ".tl-view").text)


def test_a_new_plugin(app, tmp_path):
    app.stop()
    app.tl("plugin", "new", "my-money", "--directory", str(tmp_path))
    plugin = tmp_path / "my-money"
    npm(SDK, "ci")
    npm(SDK, "run", "build")
    [packed] = json.loads(npm(SDK, "pack", "--json", "--pack-destination", str(tmp_path)))
    # Before npm looks for the version of the next release
    package = json.loads((plugin / "package.json").read_text(encoding="utf-8"))
    package["dependencies"]["@treeline-money/plugin-sdk"] = f"file:{(tmp_path / packed['filename']).as_posix()}"
    (plugin / "package.json").write_text(json.dumps(package), encoding="utf-8")
    npm(plugin, "install")
    npm(plugin, "run", "build")
    app.tl("plugin", "install", str(plugin))
    data = app.dir / "seed.sql"
    data.write_text(plugin_data.money(), encoding="utf-8")
    app.tl("query", "--allow-writes", "--file", str(data))
    app.start()

    driver = app.driver
    navigate_to(driver, "my-money-view")
    wait_for(driver, ".tl-view .currency-tab")
    spent = dict(app.query("""SELECT currency, sum(-amount)::DOUBLE FROM transactions
        WHERE amount < 0 AND posted_date >= date_trunc('month', now()::TIMESTAMP) GROUP BY currency"""))
    for currency, symbol in [("EUR", "€"), ("BRL", "R$")]:
        click(driver, ".tl-view .currency-tab", currency)
        wait_until(f"spending in {currency}", lambda: f"{symbol}{spent[currency]:,.2f}" in said(driver))
    assert not driver.find_elements(By.CSS_SELECTOR, ".toast.error, .toast-error")
