#!/usr/bin/env bash
# Apply clis/du/patches/du-wasi.patch to uutils coreutils' du. Run from the
# source dir by the eryx-build Rust lane (manifest `vendor_patch`). Idempotent.
set -euo pipefail

patch="$(dirname "${BASH_SOURCE[0]}")/du-wasi.patch"
if git apply --reverse --check "$patch" 2>/dev/null; then
    echo "patch-du: already applied"
else
    git apply "$patch"
    echo "patch-du: applied du-wasi.patch"
fi
