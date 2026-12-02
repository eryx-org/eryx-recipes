#!/usr/bin/env bash
# Patch obscura for the wasm32-wasip2 Rust lane. Run from the obscura source
# dir by the eryx-build Rust lane (manifest `vendor_patch`). Idempotent.
#
# obscura runs page JavaScript on V8, through deno_core. V8 has no
# WebAssembly port, so this build runs it on SpiderMonkey's interpreter
# instead, which does:
#
#   - vendor/deno_core is replaced by clis/obscura/shims/deno_core: a crate of
#     the same name implementing the part of deno_core's and rusty_v8's API
#     that obscura uses, over SpiderMonkey. obscura's own sources then build
#     against it nearly unchanged (see that crate's docs for what differs).
#   - The engine is StarlingMonkey's prebuilt SpiderMonkey for WASI, a static
#     library, downloaded here at a pinned commit and checksum.
#
# obscura-wasip2.patch is everything else, in obscura's own tree:
#   - obscura-js depends on that crate, and its build script writes the
#     bootstrap script out instead of building a V8 snapshot of it.
#   - The native `<select>` allocator is a Proxy instead of a V8 function
#     template with indexed interceptors, which SpiderMonkey's API can't build.
#   - reqwest 0.12 -> 0.13: 0.12 uses its browser backend on every wasm
#     target. Its TLS provider is ring (aws-lc-rs traps in wasm), installed
#     by obscura-net.
#   - WASI has no threads, processes, signals or pids. DNS resolves in place
#     instead of on tokio's blocking pool, PBKDF2 runs in place, the CLI runs
#     on the main thread, the watchdogs don't start, and `scrape` and
#     `serve --workers` (both run child processes) report that they can't.
#   - One regular expression uses \p{ID_Start}, which the engine, built
#     without ICU, doesn't have.
# obscura-lock.patch is Cargo.lock after those dependency changes.
#
# It also replaces the Liberation fonts obscura embeds for screenshots.
# obscura ships Liberation 1.07.4, which is under the Liberation Fonts
# license: GPL-2.0 with a font exception. Liberation 2.1.5 is the same
# metric-compatible family under the SIL Open Font License 1.1, so the
# command stays out of the GPL namespace.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[ -f crates/obscura-js/Cargo.toml ] || { echo "patch-obscura-wasip2: not in the obscura source dir" >&2; exit 1; }

for patch in obscura-wasip2.patch obscura-lock.patch; do
    if git apply --reverse --check "$HERE/$patch" 2>/dev/null; then
        echo "patch-obscura-wasip2: $patch is already applied"
    else
        git apply "$HERE/$patch" || { echo "patch-obscura-wasip2: ERROR — $patch doesn't apply (upstream changed?)" >&2; exit 1; }
        echo "patch-obscura-wasip2: applied $patch"
    fi
done

# The deno_core stand-in, copied in so cargo builds it as part of this tree.
rm -rf vendor/deno_core
cp -r "$HERE/../shims/deno_core" vendor/deno_core

# StarlingMonkey's SpiderMonkey build for WASI, where the stand-in's build
# script looks for it. The tag is the commit of bytecodealliance/firefox it
# was built from (StarlingMonkey's cmake/spidermonkey.cmake, SM_TAG).
SM_TAG=bb93a54a5cfce0401bade5dd3fa2b6e27e9bc63b
SM_SHA256=ed0096fcfd2b930c8f30384700017d46b7eed18e1aa7264eae1bc76ee1a52bfb
SM_URL="https://github.com/bytecodealliance/StarlingMonkey/releases/download/libspidermonkey_$SM_TAG/spidermonkey-static-release.tar.gz"
SM_DIR=spidermonkey
if [ "$(cat "$SM_DIR/.sha256" 2>/dev/null)" != "$SM_SHA256" ]; then
    rm -rf "$SM_DIR"
    mkdir -p "$SM_DIR"
    curl -fsSL --retry 3 -o "$SM_DIR/spidermonkey.tar.gz" "$SM_URL"
    echo "$SM_SHA256  $SM_DIR/spidermonkey.tar.gz" | sha256sum -c - >/dev/null || {
        echo "patch-obscura-wasip2: ERROR — SpiderMonkey archive checksum mismatch" >&2
        exit 1
    }
    tar -xzf "$SM_DIR/spidermonkey.tar.gz" -C "$SM_DIR" --strip-components=1
    rm "$SM_DIR/spidermonkey.tar.gz"
    echo "$SM_SHA256" > "$SM_DIR/.sha256"
    echo "patch-obscura-wasip2: fetched SpiderMonkey ($SM_TAG)"
fi
[ -f "$SM_DIR/libspidermonkey.a" ] || { echo "patch-obscura-wasip2: ERROR — no libspidermonkey.a in the archive" >&2; exit 1; }

# Liberation 2.1.5 (OFL-1.1) over the embedded Liberation 1.07.4 (GPL-2.0
# with a font exception), under the file names obscura-render embeds.
FONTS=crates/obscura-render/assets
FONTS_SHA256=7191c669bf38899f73a2094ed00f7b800553364f90e2637010a69c0e268f25d0
FONTS_URL=https://github.com/liberationfonts/liberation-fonts/files/7261482/liberation-fonts-ttf-2.1.5.tar.gz
if [ "$(cat "$FONTS/.liberation-sha256" 2>/dev/null)" != "$FONTS_SHA256" ]; then
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    curl -fsSL --retry 3 -o "$tmp/fonts.tar.gz" "$FONTS_URL"
    echo "$FONTS_SHA256  $tmp/fonts.tar.gz" | sha256sum -c - >/dev/null || {
        echo "patch-obscura-wasip2: ERROR — Liberation fonts archive checksum mismatch" >&2
        exit 1
    }
    tar -xzf "$tmp/fonts.tar.gz" -C "$tmp" --strip-components=1
    for family in Sans Serif Mono; do
        lower="$(echo "$family" | tr '[:upper:]' '[:lower:]')"
        for style in Regular: Bold:-bold Italic:-oblique BoldItalic:-boldoblique; do
            src="$tmp/Liberation$family-${style%%:*}.ttf"
            dst="$FONTS/liberation-$lower${style#*:}.ttf"
            [ -f "$src" ] && [ -f "$dst" ] || { echo "patch-obscura-wasip2: ERROR — $src or $dst is missing" >&2; exit 1; }
            cp "$src" "$dst"
        done
    done
    echo "$FONTS_SHA256" > "$FONTS/.liberation-sha256"
    echo "patch-obscura-wasip2: embedded fonts are Liberation 2.1.5"
fi
