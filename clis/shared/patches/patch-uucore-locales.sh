#!/usr/bin/env bash
# Embed uucore's locale files in a fixed order, so rebuilds reproduce. Run
# from a uutils coreutils checkout (a recipe's `vendor_patch`, or another
# patch script). Idempotent.
#
# On WASI, uucore's build.rs embeds every .ftl file in a util's locales
# directory in read_dir order, which differs between filesystems, so the same
# source can build to different bytes: a rebuild of eryx:du@0.13.0-r.1 came
# out with en-US and fr-FR swapped. This sorts them by name, as eryx's
# patch-uucore-wasip2.sh does for coreutils (eryx-org/eryx#1338).
set -euo pipefail

build=src/uucore/build.rs
[ -f "$build" ] || { echo "patch-uucore-locales: $build not found (wrong dir?)" >&2; exit 1; }
if grep -q 'eryx: sorted locales' "$build"; then
    echo "patch-uucore-locales: already patched"
    exit 0
fi
perl -0pi -e 's/\Qfor entry in std::fs::read_dir(locale_dir)? {\E/\/\/ eryx: sorted locales\n        for entry in {\n            let mut entries: Vec<_> = std::fs::read_dir(locale_dir)?.collect();\n            entries.sort_by_key(|e| e.as_ref().ok().map(std::fs::DirEntry::file_name));\n            entries\n        } {/' "$build"
grep -q 'eryx: sorted locales' "$build" || {
    echo "patch-uucore-locales: failed to patch the locale order in $build" >&2
    exit 1
}
echo "patch-uucore-locales: locales embedded in name order"
