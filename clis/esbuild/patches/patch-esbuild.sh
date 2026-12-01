#!/usr/bin/env bash
# Applies the esbuild-*.patch files beside it to esbuild's own sources. Run
# from the esbuild directory after `go mod vendor`. esbuild's sources stay
# patched in the checkout between builds, so a patch that's already in is
# skipped. Idempotent.
set -euo pipefail

dir="$(dirname "${BASH_SOURCE[0]}")"

apply() {
    if git apply --reverse --check "$dir/$1" 2>/dev/null; then
        echo "$1: already applied"
    else
        git apply "$dir/$1"
        echo "$1: applied"
    fi
}
# Every identifier read as the start of its file under wasm32: see the patch.
apply esbuild-load-name-int.patch
# Directories outside the preopens count as missing, not as errors.
apply esbuild-wasi-outside-preopens.patch
