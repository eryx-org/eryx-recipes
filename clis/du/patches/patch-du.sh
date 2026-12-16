#!/usr/bin/env bash
# Apply clis/du/patches/du-wasi.patch to uutils' source, and sort uucore's
# embedded locale files so rebuilds reproduce. Run from the source dir by the
# eryx-build Rust lane (manifest `vendor_patch`). Idempotent.
set -euo pipefail

dir="$(dirname "${BASH_SOURCE[0]}")"
patch="$dir/du-wasi.patch"
if git apply --reverse --check "$patch" 2>/dev/null; then
    echo "patch-du: already applied"
else
    git apply "$patch"
    echo "patch-du: applied du-wasi.patch"
fi
"$dir/../../shared/patches/patch-uucore-locales.sh"
