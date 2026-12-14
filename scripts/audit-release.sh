#!/bin/bash
# Inspect before stripping, and inspect embedded strings independently.
set -euo pipefail
manager=$1
guard=$2
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
/usr/bin/nm "$manager" > "$scratch/names"
/usr/bin/nm "$guard" >> "$scratch/names"
grep -q 'profile_harbor' "$scratch/names" || { echo "Missing manager symbols for audit" >&2; exit 1; }
/usr/bin/strings -a "$manager" > "$scratch/strings"
/usr/bin/strings -a "$guard" >> "$scratch/strings"
if [[ -n "${HOME:-}" ]] && grep -Fq -- "$HOME/" "$scratch/strings"; then
  echo 'Local home directory embedded in release binary' >&2
  exit 1
fi
if grep -Eq 'desktop_flow|sacrificial_manager|baseline_record|audit_listeners|HARBOR_(BASELINE|TEST_|MIGRATION_COPY|GUARD_TRACE|DNS_HOST)|done-healthy-firefox' "$scratch/names" "$scratch/strings"; then
  echo 'Test code or fixture marker in release binary' >&2
  exit 1
fi
echo 'Release symbol and fixture-marker audit passed'
