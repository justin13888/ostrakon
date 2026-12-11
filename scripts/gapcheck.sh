#!/usr/bin/env bash
# Re-validate a live archive against the current strict models, offline:
# copies it to a scratch dir (so a running capture's lock is not touched),
# rebuilds the index there, and lists gaps. Usage: scripts/gapcheck.sh ARCHIVE
set -euo pipefail
src="${1:?archive dir}"
here="$(cd "$(dirname "$0")/.." && pwd)"
scratch="${GAPCHECK_DIR:-/tmp/ostrakon-gapcheck}"
rm -rf "$scratch"
mkdir -p "$scratch"
# Records only; blobs are not needed to validate models.
cp -r "$src/bundles" "$src/staging" "$src/REPO.json" "$scratch/"
mkdir -p "$scratch/blobs"
cp "$src/FORMAT.md" "$scratch/" 2>/dev/null || true
CAP_MEM=3G "$here/scripts/capped.sh" "$here/target/release/ostrakon" -a "$scratch" reindex >/dev/null
"$here/target/release/ostrakon" -a "$scratch" gaps
