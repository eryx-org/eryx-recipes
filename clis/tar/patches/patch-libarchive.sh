#!/usr/bin/env bash
# Apply clis/tar/patches/libarchive-wasi.patch to libarchive's source. Run
# from the source dir by the eryx-build C lane (manifest `vendor_patch`).
# Idempotent.
set -euo pipefail

dir="$(dirname "${BASH_SOURCE[0]}")"
if git apply --reverse --check "$dir/libarchive-wasi.patch" 2>/dev/null; then
    echo "patch-libarchive: already applied"
else
    git apply "$dir/libarchive-wasi.patch"
    echo "patch-libarchive: applied libarchive-wasi.patch"
fi
