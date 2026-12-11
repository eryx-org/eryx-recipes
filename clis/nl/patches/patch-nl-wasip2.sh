#!/usr/bin/env bash
# Patch uutils coreutils for building nl in the wasm32-wasip2 Rust lane. Run
# from the uutils source dir by the eryx-build Rust lane (manifest
# `vendor_patch`). Idempotent.
set -euo pipefail

# ---------------------------------------------------------------------------
# Embed the locale files in a fixed order, so rebuilds reproduce.
#
# On WASI, uucore's build.rs embeds every .ftl file in a util's locales
# directory in read_dir order, which differs between filesystems, so the same
# source could give a different component. Sort them by name. This is the
# same change eryx's coreutils patch (patch-uucore-wasip2.sh) makes.
# ---------------------------------------------------------------------------
build=src/uucore/build.rs
[ -f "$build" ] || { echo "patch-nl-wasip2: $build not found (wrong dir?)" >&2; exit 1; }
if grep -q 'eryx: sorted locales' "$build"; then
    echo "patch-nl-wasip2: locale order already patched"
else
    perl -0pi -e 's/\Qfor entry in std::fs::read_dir(locale_dir)? {\E/\/\/ eryx: sorted locales\n        for entry in {\n            let mut entries: Vec<_> = std::fs::read_dir(locale_dir)?.collect();\n            entries.sort_by_key(|e| e.as_ref().ok().map(std::fs::DirEntry::file_name));\n            entries\n        } {/' "$build"
    grep -q 'eryx: sorted locales' "$build" || {
        echo "patch-nl-wasip2: ERROR — failed to patch locale order in $build" >&2
        exit 1
    }
    echo "patch-nl-wasip2: locales embedded in name order in $build"
fi
