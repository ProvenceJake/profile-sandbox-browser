#!/bin/bash
# Install a verified, minimal Rust toolchain into a caller-owned temporary prefix.
set -euo pipefail
[[ $(uname -sm) == 'Darwin arm64' && $# == 1 && ! -e "$1" ]]
prefix=$1
mkdir -p "$prefix"
download=$(mktemp -d "${TMPDIR:-/tmp}/harbor-rust.XXXXXXXX")
trap 'rm -rf "$download"' EXIT
version=1.100.1
for component in rustc rust-std cargo; do
  case "$component" in
    rustc) digest=48a4996564c1abca4cc127fb6c4a074fa3f30a5a4e28541352410507dd994201 ;;
    rust-std) digest=8095a1b29a4ea8cc9233515a47aacc7708c2ff79a5b9b914242ce4dff1627b84 ;;
    cargo) digest=cac3f5071773bce283547d7077c6503762d416f30eaf6cfdb0fca7664bd1887f ;;
  esac
  package="$component-$version-aarch64-apple-darwin"
  curl --proto '=https' -fLsS --retry 2 "https://static.rust-lang.org/dist/2026-11-27/$package.tar.xz" -o "$download/pkg.tar.xz"
  (cd "$download" && echo "$digest  pkg.tar.xz" | shasum -a 256 -c -)
  tar -xJf "$download/pkg.tar.xz" -C "$download"
  "$download/$package/install.sh" --prefix="$prefix" --disable-ldconfig >/dev/null
  rm -rf "$download/$package"
done
# The standalone Darwin objcopy resolves LLVM relative to its own target bin directory.
hostlib="$prefix/lib/rustlib/aarch64-apple-darwin/lib"
if [[ ! -e "$hostlib/libLLVM.dylib" ]]; then
  ln -s ../../../libLLVM.dylib "$hostlib/libLLVM.dylib"
fi
"$prefix/lib/rustlib/aarch64-apple-darwin/bin/rust-objcopy" --version >/dev/null
"$prefix/bin/rustc" -V
