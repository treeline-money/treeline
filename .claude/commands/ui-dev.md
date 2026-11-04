---
name: ui-dev
description: Drive the desktop app via WebDriver for UI work — launch, screenshot, click, iterate. Use when modifying Svelte/CSS so changes are verified visually, not assumed.
allowed-tools: Bash, Read, Glob, Grep, Edit, Write
---

# UI Development

The Treeline desktop app is Tauri + Svelte 5. Vite's HMR reloads the frontend on save, so after `launch` you can iterate without relaunching.

## Commands

All from `desktop/e2e/`:

```bash
uv run python explore.py launch                           # Start (once), reusing the sandbox
uv run python explore.py launch --fresh --seed multi-currency  # Wipe + reseed from seeds/<name>.json
uv run python explore.py wait '.row-balance' --text 'R$'  # Wait for render before screenshotting
uv run python explore.py screenshot /tmp/ui.png           # Save PNG, then Read it
uv run python explore.py click '[data-testid="sidebar-budget"]'
uv run python explore.py eval 'return document.title'    # Arbitrary JS
uv run python explore.py html 'aside.sidebar'            # outerHTML
uv run python explore.py kill                             # Stop
```

Sandbox at `~/.treeline-e2e-sandbox`, seeded on first launch and reused after. Named seeds in `seeds/*.json`: `default` (2 CSV accounts), `net-worth` (7 USD accounts with balance history), `multi-currency` (net-worth + BRL and EUR accounts). `explore.py status` shows which seed is loaded. Seeding uses `target/debug/tl` (`cargo build -p treeline-cli`). Launch turns demo mode off — demo mode swaps in `demo.duckdb`, so checks would silently run against demo data.

Cross-check UI numbers against the CLI on the same data: `TREELINE_DIR=~/.treeline-e2e-sandbox target/debug/tl query "..."` works while the app is running.

## Rules

- Screenshot before/after any visual change, Read the PNG. Don't claim done without looking.
- Use `wait` after `click` instead of `sleep`, so screenshots never catch a half-rendered page.
- Start verification of a change with `launch --fresh --seed <name>` so results don't depend on leftover sandbox state.
- Keep the app running across prompts in the same session — cold launch is slow.
- Stable selectors: `[data-testid="sidebar-<viewId>"]`, `[data-testid="tab-<viewId>"]`, `.tab-content.active`.
- To force a conditional state (banners, modals), use `eval` for quick checks or add an env-guarded dev mechanism — never ship it.
