#!/usr/bin/env bash
# Verify a published release candidate from the outside, the way users get it.
# Stands in for a manual desktop auto-update test on releases that don't
# change the UI. Run on a Mac (it checks notarization).
#
#   scripts/verify_release.sh VERSION
#
# Checks:
#  1. latest-staging.json offers VERSION on every platform; every download
#     works and its updater signature verifies against the app's public key.
#  2. The Apple silicon app is VERSION, code-signed, and notarized.
#  3. The released macOS CLI is VERSION and passes the hub end-to-end check.
#  4. Before it's promoted: everyone is still offered the previous release.
#     After: the previous release's CLI runs `tl update --yes` and comes back
#     as VERSION.
set -euo pipefail

VERSION="${1:?usage: verify_release.sh VERSION}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
REPO="treeline-money/treeline"
DL="https://github.com/$REPO/releases/download"
WORK="$(mktemp -d -t tl-release)"
trap 'rm -rf "$WORK"' EXIT
FAILED=0
pass() { echo "  PASS  $*"; }
fail() { echo "  FAIL  $*"; FAILED=1; }
cd "$WORK"

echo "== 1. Update manifest and downloads"
curl -fsSL -o staging.json "$DL/$VERSION/latest-staging.json"
PUBKEY="$(python3 -I -c "import json,sys;print(json.load(open(sys.argv[1]))['plugins']['updater']['pubkey'])" "$ROOT/desktop/src-tauri/tauri.conf.json")"
[ "$(python3 -I -c "import json;print(json.load(open('staging.json'))['version'])")" = "$VERSION" ] \
  && pass "manifest offers $VERSION" || fail "manifest version mismatch"
python3 -I -c "
import json
for k, v in json.load(open('staging.json'))['platforms'].items():
    print(k, v['url'], v['signature'])" > platforms.txt
while read -r platform url sig; do
  mkdir "dl-$platform"
  if curl -fsSL -o "dl-$platform/file" "$url"; then
    if python3 -I "$ROOT/scripts/verify_update_signature.py" "dl-$platform/file" "$sig" "$PUBKEY" >/dev/null; then
      pass "$platform: downloads, signature valid"
    else
      fail "$platform: signature INVALID"
    fi
  else
    fail "$platform: download failed ($url)"
  fi
done < platforms.txt

echo "== 2. macOS app"
if [ -f dl-darwin-aarch64/file ]; then
  mkdir app && tar xzf dl-darwin-aarch64/file -C app
  APP="app/Treeline.app"
  V="$(defaults read "$PWD/$APP/Contents/Info.plist" CFBundleShortVersionString)"
  [ "$V" = "$VERSION" ] && pass "app version $V" || fail "app version $V"
  codesign --verify --deep --strict "$APP" 2>/dev/null && pass "code signature" || fail "code signature"
  spctl -a -t exec -vv "$APP" 2>&1 | grep -q "Notarized Developer ID" && pass "notarized" || fail "not notarized"
else
  fail "no darwin-aarch64 download"
fi

echo "== 3. Released CLI, hub end to end"
curl -fsSL -o tl "$DL/$VERSION/tl-macos-arm64" && chmod +x tl
python3 -I "$ROOT/scripts/e2e_hub.py" ./tl --expect-version "$VERSION" | sed 's/^/  /' \
  && pass "released CLI passes hub e2e" || fail "released CLI failed hub e2e"

echo "== 4. CLI upgrade path"
LATEST="$(gh release view --repo "$REPO" --json tagName -q .tagName)"
if [ "$LATEST" != "$VERSION" ]; then
  # Held back until it's promoted, so there's nothing to upgrade to yet.
  # Only where the address leads: downloads of cli.json, hub.json and latest.json
  # are how we count who uses Treeline.
  OFFERED="$(curl -fsS -o /dev/null -w '%{redirect_url}' "https://github.com/$REPO/releases/latest/download/cli.json")"
  [ "$OFFERED" = "$DL/$LATEST/cli.json" ] && pass "held back: everyone still gets $LATEST" || fail "tl update offers $OFFERED"
  echo "  Run this again after promoting, to check the upgrade."
  echo
  if [ "$FAILED" = 0 ]; then echo "RELEASE $VERSION READY TO PROMOTE"; else echo "RELEASE $VERSION FAILED VERIFICATION"; exit 1; fi
  exit 0
fi
pass "promoted: GitHub's latest release"
PREV="$(gh release list --repo "$REPO" -L 10 --json tagName -q '.[].tagName' | grep -vx "$VERSION" | head -1)"
mkdir -p upgrade/home upgrade/treeline
curl -fsSL -o upgrade/tl "$DL/$PREV/tl-macos-arm64" && chmod +x upgrade/tl
BEFORE="$(HOME="$WORK/upgrade/home" TREELINE_DIR="$WORK/upgrade/treeline" upgrade/tl --version)"
if HOME="$WORK/upgrade/home" TREELINE_DIR="$WORK/upgrade/treeline" upgrade/tl update --yes >upgrade/log 2>&1; then
  AFTER="$(HOME="$WORK/upgrade/home" TREELINE_DIR="$WORK/upgrade/treeline" upgrade/tl --version)"
  case "$AFTER" in
    *"$VERSION"*) pass "tl update: $BEFORE -> $AFTER" ;;
    *) fail "tl update left version at $AFTER"; tail -5 upgrade/log ;;
  esac
else
  fail "tl update failed"; tail -5 upgrade/log
fi

echo
if [ "$FAILED" = 0 ]; then echo "RELEASE $VERSION VERIFIED"; else echo "RELEASE $VERSION FAILED VERIFICATION"; exit 1; fi
