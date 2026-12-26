---
name: ui-dev
description: Drive the desktop app via WebDriver for UI work — launch, screenshot, click, iterate. Use when modifying Svelte/CSS so changes are verified visually, not assumed.
allowed-tools: Bash, Read, Glob, Grep, Edit, Write
---

# UI Development

The whole app runs, with the core and a database, and shows Svelte and CSS changes right after saving. Launch it once and keep it running: the first launch compiles for a few minutes, later ones take seconds.

All from `desktop/e2e/`:

```bash
uv run python explore.py launch                                # Start, with the data from last time
uv run python explore.py launch --fresh --seed multi-currency  # Start over from seeds/<name>.json
uv run python explore.py do <<'STEPS'                          # Run steps, in Python
navigate_to(d, "accounts")
click(d, ".row", "Chase Checking")
click(d, ".snapshots-btn", "Recalculate")
fill(d, "#balance-input", "100")
screenshot(d, "recalculate")
STEPS
uv run python explore.py kill                                  # Stop
```

Put everything up to the next thing you need to look at in one `do`. It prints where the screenshot is; Read it. If a step fails, it stops there and takes a screenshot too.

**In `do`:** `d` is the app, and everything in `helpers.py` is there: `click`, `click_button`, `fill`, `press`, `wait_for`, `wait_text`, `wait_gone`, `open_settings`, `screenshot` and more. They wait by themselves, so don't sleep. Also:
- `print(js("return document.title"))` runs JavaScript in the app.
- `print(tl("query", "SELECT ..."))` runs `tl` on the same data, to compare what's shown with what's stored.

**Seeds:** `default` (2 CSV accounts), `net-worth` (7 USD accounts with balance history), `multi-currency` (net-worth plus BRL and EUR accounts). They need `cargo build -p treeline-cli` first.

## Rules

- Screenshot before and after any visual change, and look at both. Don't claim done without looking.
- Start checking a change with `launch --fresh --seed <name>`, so leftover data doesn't matter.
- Stable selectors: `[data-testid="sidebar-<viewId>"]`, `[data-testid="tab-<viewId>"]`, `.tab-content.active`.
- Clicking an option in a dropdown does nothing. Set its value with `js` and dispatch a `change` event.
- When the steps show something that should keep working, move them into a `test_*.py`. They work there as they are, with `app.driver` for `d`.
