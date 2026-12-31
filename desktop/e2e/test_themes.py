"""Themes: everybody gets the new ones, and people's own stay."""

import json
import shutil

from selenium.webdriver.common.by import By
from selenium.webdriver.common.keys import Keys

from conftest import DESKTOP_DIR
from helpers import click, close_settings, open_settings, press, screenshot, wait_for, wait_gone, wait_until

SEED = {"settings": {"theme": "mine"}}
SHIPPED = DESKTOP_DIR / "src" / "lib" / "sdk" / "themes"


def page(driver):
    return driver.execute_script("return document.documentElement.style.getPropertyValue('--bg-primary')")


def open_picker(app):
    click(app.driver, ".statusbar-right [aria-haspopup=listbox]")
    wait_for(app.driver, ".themes")
    return {e.get_attribute("data-theme"): e.text.strip(" ✓\n") for e in app.driver.find_elements(By.CSS_SELECTOR, ".themes .theme")}


def saved(app):
    return json.loads((app.dir / "settings.json").read_text())["app"]["theme"]


def test_old_copies_dont_hide_the_new_ones(app):
    """Older versions put Dark and Light in the folder. And somebody made two themes."""
    app.stop()
    folder = app.dir / "themes"
    folder.mkdir(exist_ok=True)
    for name in ("dark.json", "light.json"):
        shutil.copy(SHIPPED / name, folder / name)
    mine = {"id": "mine", "name": "Mine", "extends": "light", "variables": {"--bg-primary": "#abcdef"}}
    (folder / "mine.json").write_text(json.dumps(mine))
    (folder / "ink.json").write_text(json.dumps({**mine, "id": "ink", "name": "My ink"}))
    app.start()
    wait_until("its own theme", lambda: page(app.driver) == "#abcdef")
    themes = open_picker(app)
    assert {"dark", "light", "midnight", "ledger", "mine"} <= themes.keys()
    assert themes["dark"] == "Treeline Dark" and themes["ink"] == "My ink"
    screenshot(app.driver, "themes-picker")


def test_looking_changes_nothing(app):
    driver = app.driver
    press(driver, Keys.ARROW_DOWN)
    wait_until("another one", lambda: page(driver) != "#abcdef")
    press(driver, Keys.ESCAPE)
    wait_gone(driver, ".themes")
    assert page(driver) == "#abcdef" and saved(app) == "mine"


def test_choosing_stays(app):
    open_picker(app)
    click(app.driver, "[data-theme=terminal]")
    wait_gone(app.driver, ".themes")
    wait_until("saved", lambda: saved(app) == "terminal")
    app.restart()
    wait_until("Terminal", lambda: page(app.driver) == "#050805")
    assert app.driver.execute_script("return document.documentElement.style.colorScheme") == "dark"


def test_in_settings(app):
    driver = app.driver
    open_settings(driver, "Appearance")
    wait_for(driver, ".theme-options")
    click(driver, ".theme-option", "Sakura")
    wait_until("Sakura", lambda: saved(app) == "sakura" and page(driver) == "#fff6f8")
    screenshot(driver, "themes-settings")
    click(driver, ".theme-option", "Like the system")
    wait_until("the system's", lambda: saved(app) == "system" and page(driver) in ("#1a1a19", "#f5f5f4"))
    close_settings(driver)


def test_nothing_is_loaded_from_the_internet(app):
    """Not even a font: whoever it comes from would know that somebody uses Treeline."""
    app.restart()
    wait_for(app.driver, ".statusbar-right")
    loaded = "return [...document.fonts].some(f => f.family.includes('Outfit') && f.status === 'loaded')"
    wait_until("the font of Treeline's name", lambda: app.driver.execute_script(loaded))
    came_from = app.driver.execute_script(
        "return performance.getEntriesByType('resource').map(r => r.name).filter(n => !new URL(n).hostname.endsWith('localhost'))")
    assert came_from == []
