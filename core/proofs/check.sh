#!/bin/bash
# Translate core/src/services/merge/together.rs to Lean, and check what Proof.lean says
# about it. Needs rustup and elan (https://github.com/leanprover/elan). The first time, it
# downloads Aeneas and Lean's library: that's 8 GB.
set -euo pipefail
cd "$(dirname "$0")"

VERSION=nightly-2026.12.30-f06cd91
case "$(uname -sm)" in
  "Darwin arm64") PLATFORM=macos-aarch64 ;;
  "Linux x86_64") PLATFORM=linux-x86_64 ;;
  "Linux aarch64") PLATFORM=linux-aarch64 ;;
  *) echo "Aeneas isn't available for $(uname -sm)."; exit 1 ;;
esac

if [ "$(cat tools/version 2>/dev/null)" != "$VERSION" ]; then
  rm -rf tools && mkdir tools
  curl -fsSL "https://github.com/AeneasVerif/aeneas/releases/download/$VERSION/aeneas-$PLATFORM.tar.gz" | tar xz -C tools
  echo "$VERSION" > tools/version
fi

RUST="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' tools/rust-toolchain)"
rustup toolchain install "$RUST" --profile minimal --component rustc-dev,llvm-tools,rust-src

rm -f Together.lean together.llbc
PATH="$PWD/tools:$PATH" RUSTUP_TOOLCHAIN="$RUST" tools/charon cargo --preset=aeneas
tools/aeneas -backend lean together.llbc -dest .

# Only what's compiled already: building all of Lean's library takes hours.
(cd tools/backends/lean && lake exe cache get)
mkdir -p .lake && [ -e .lake/packages ] || ln -s ../tools/backends/lean/.lake/packages .lake/packages
lake build Proof 2>&1 | tee proof.txt
# A gap in a proof is only a warning in Lean.
if grep -E "sorry|sorryAx" proof.txt; then echo "Something isn't proven."; exit 1; fi
[ "$(grep -c "depends on axioms: \[propext, Classical.choice, Quot.sound\]" proof.txt)" = 4 ]
echo "Proven."
