#!/usr/bin/env bash
# Pre-push verification gate for changes shipped without a human review.
#
#   scripts/verify.sh [base-ref]      (default base: origin/main)
#
# 1. Flags changes that need a human: desktop UI, or frozen areas
#    (encryption, keychain, DuckDB extension loading, release workflows).
# 2. Runs the core + CLI test suites isolated from real user data: a throwaway
#    TREELINE_DIR and HOME, and a separate keychain service name.
# 3. Builds the release CLI and runs the hub end-to-end check against it
#    (scripts/e2e_hub.py: real `tl serve`, OAuth, MCP calls, fake bank API).
# 4. Builds the docs site if docs changed.
# 5. Confirms the real ~/.treeline keychain entry and database weren't touched.
#
# Exit codes: 0 pass, 1 fail, 2 needs a human (nothing else was run).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BASE="${1:-origin/main}"
cd "$ROOT"

say() { printf '\n== %s\n' "$*"; }

# --- 1. What changed, and does it need a human? -----------------------------
git rev-parse --verify -q "$BASE" >/dev/null || { echo "verify.sh: base ref '$BASE' not found (git fetch?)"; exit 1; }
say "Changes vs $BASE"
CHANGED="$( { git diff --name-only "$BASE"...HEAD; git diff --name-only; git diff --name-only --cached; \
              git ls-files --others --exclude-standard; } | sort -u)"
echo "${CHANGED:-<none>}"

NEEDS_HUMAN=()
while IFS= read -r f; do
  case "$f" in
    desktop/src/*) NEEDS_HUMAN+=("UI: $f") ;;
    core/src/services/encryption.rs|core/src/services/keychain.rs) NEEDS_HUMAN+=("frozen (encryption): $f") ;;
    .github/workflows/release.yml|.github/workflows/promote.yml) NEEDS_HUMAN+=("frozen (release): $f") ;;
  esac
done <<< "$CHANGED"
# DuckDB extension loading and connection config live inside a big file, so
# look at the changed lines rather than the path.
if git diff "$BASE" -- core/src/adapters/duckdb.rs | grep -E '^[-+]' | grep -vE '^(\+\+\+|---)' \
    | grep -qE 'ensure_encryption_support|INSTALL |LOAD |autoload|base_config|max_memory|Config::default'; then
  NEEDS_HUMAN+=("frozen (DuckDB extensions/config): core/src/adapters/duckdb.rs")
fi
if [ ${#NEEDS_HUMAN[@]} -gt 0 ]; then
  say "NEEDS A HUMAN"
  printf '  %s\n' "${NEEDS_HUMAN[@]}"
  exit 2
fi

# --- Isolation ----------------------------------------------------------------
REAL_HOME="$HOME"
REAL_DB="$REAL_HOME/.treeline/treeline.duckdb"
keychain_entry() {
  if [ "$(uname)" = Darwin ] && security find-generic-password -s treeline -a encryption-key >/dev/null 2>&1; then
    echo present
  else
    echo absent
  fi
}
db_stamp() { [ -f "$REAL_DB" ] && stat -f '%m %z' "$REAL_DB" 2>/dev/null || echo none; }
KEYCHAIN_BEFORE="$(keychain_entry)"
DB_BEFORE="$(db_stamp)"

SANDBOX="$(mktemp -d -t tl-verify)"
trap 'rm -rf "$SANDBOX"' EXIT
mkdir -p "$SANDBOX/home" "$SANDBOX/treeline"
export CARGO_HOME="${CARGO_HOME:-$REAL_HOME/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$REAL_HOME/.rustup}"
export HOME="$SANDBOX/home"
export TREELINE_DIR="$SANDBOX/treeline"
export TL_KEYCHAIN_SERVICE="treeline-verify"
export TREELINE_DISABLE_UPDATE_CHECKS=1
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"

# --- 2. Tests -----------------------------------------------------------------
say "cargo test (core + cli)"
if ! cargo test -q --workspace >"$SANDBOX/test.log" 2>&1; then
  grep -E 'FAILED|panicked|^error' "$SANDBOX/test.log" | head -40
  echo "TESTS FAILED (rerun: cargo test --workspace)"
  exit 1
fi
grep -c '^test result: ok' "$SANDBOX/test.log" | xargs -I{} echo "{} test binaries passed"

# --- 3. Release CLI + hub end to end -------------------------------------------
say "Release build + hub end-to-end"
cargo build -q --release -p treeline-cli
python3 -I "$ROOT/scripts/e2e_hub.py" "$TARGET/release/tl"

# --- 4. Docs ------------------------------------------------------------------
if grep -q '^docs/' <<< "$CHANGED"; then
  say "Docs build"
  (cd docs && { [ -d node_modules ] || npm ci --silent >/dev/null 2>&1; } && npm run build >"$SANDBOX/docs.log" 2>&1) || { echo "DOCS BUILD FAILED (rerun: cd docs && npm run build)"; exit 1; }
  echo "docs build ok"
fi

# --- 5. Real data untouched ---------------------------------------------------
say "Real data untouched"
HOME="$REAL_HOME"
KEYCHAIN_AFTER="$(keychain_entry)"
DB_AFTER="$(db_stamp)"
if [ "$KEYCHAIN_BEFORE" != "$KEYCHAIN_AFTER" ]; then
  echo "FAIL: real keychain entry went from $KEYCHAIN_BEFORE to $KEYCHAIN_AFTER"
  exit 1
fi
echo "keychain entry: $KEYCHAIN_AFTER (unchanged)"
if [ "$DB_BEFORE" != "$DB_AFTER" ]; then
  echo "WARNING: ~/.treeline/treeline.duckdb changed during verify. The desktop app"
  echo "         may have written it; if it wasn't running, investigate before shipping."
else
  echo "~/.treeline/treeline.duckdb unchanged"
fi

say "VERIFY PASSED"
