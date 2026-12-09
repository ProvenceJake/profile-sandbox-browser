#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $(id -u) == 0 ]]; then
  echo "Run as the desktop user. Use --sudo-capture to authorize tcpdump only." >&2
  exit 2
fi
command -v node >/dev/null || { echo "Node.js 22+ is required." >&2; exit 2; }
export MACOSX_DEPLOYMENT_TARGET=15.0
if ! command -v cargo >/dev/null; then
  # Use an ephemeral toolchain on Macs without Rust. Never edit shell startup files.
  scratch=$(mktemp -d "${TMPDIR:-/tmp}/harbor-test.XXXXXXXX")
  trap 'rm -rf "$scratch"' EXIT
  export CARGO_HOME="$scratch/cargo" RUSTUP_HOME="$scratch/rustup" CARGO_TARGET_DIR="$scratch/target"
  scripts/bootstrap-rust.sh "$scratch/toolchain"
  export PATH="$scratch/toolchain/bin:$PATH"
else
  export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/.build/target}"
fi
version=$(/usr/bin/plutil -extract version raw src-tauri/tauri.conf.json)
if [[ ! -f "dist/Profile-Harbor-$version-mac-arm64.zip" ]]; then
  scripts/package.sh
fi
node tests/isolation.mjs "$@"
