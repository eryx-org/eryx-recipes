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
#   - The engine is SpiderMonkey built from source for WASI, with ICU, at
#     the commit StarlingMonkey builds its own from (below).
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
# obscura-lock.patch is Cargo.lock after those dependency changes.
#
# The rest fix what obscura gets wrong on any engine, in the order they
# apply (each is a candidate to send upstream):
#   - obscura-text.patch: a button is as wide as its label in the font it is
#     drawn in, plus its inner boxes' padding; a glyph drawn at a fractional
#     x keeps its right edge (swash cuts it off); and web fonts declared by
#     rules a script inserted (CSS-in-JS) are loaded.
#   - obscura-css-color.patch: relative colours, `rgb(from ...)` and
#     `hsl(from ...)`, with calc() in the channels.
#   - obscura-canvas.patch: the 2D canvas draws with tiny-skia: paths,
#     Path2D, clip(), transforms, and text that is measured and drawn in a
#     real font. Upstream's is a placeholder.
#   - obscura-layout.patch: `height: 100%` resolves under a stretched item of
#     a row flex container; a full-span subgrid takes its parent's fixed
#     columns (a data grid's rows); only list items that are blocks get a
#     marker; a box-shadow's blur fades for opaque colours too.
#   - obscura-web-api.patch: `new Headers([[name, value]])` takes the pairs,
#     and an error logged to the console says what it is.
#   - obscura-fetch.patch: the default settle waits for requests the page
#     starts late (a dashboard's queries, issued once its code has loaded)
#     instead of returning a second into the settle, and `--max-wait N`
#     raises its 5-second cap for a slow host (`--wait N` is a fixed delay);
#     `--dump` with
#     `--screenshot` prints the dump from the same load; and `--dump text`
#     leaves out <noscript> and <template> content.
#   - obscura-mask.patch: `--mask SELECTOR` paints solid boxes over what it
#     matches in the screenshot, and password and one-time-code inputs,
#     [data-private] and [data-pages-redact] always.
#   - obscura-frames.patch: frames are painted. Upstream never paints an
#     iframe's document, and lays every frame out at 300x150; here a frame
#     gets its iframe's content box as its viewport (and a `resize` event),
#     its images and fonts load through the page, and its document is
#     painted where the iframe is, like a canvas. A data: frame's document
#     loads (upstream only fetches over the network). Messages between
#     realms carry a structured clone (an ArrayBuffer arrives as one) and
#     transferred MessagePorts, where upstream sends JSON and drops ports;
#     a frame's failing script is reported. Masks are searched in each
#     frame's own realm, so a sandboxed frame the page can't read is covered
#     too. Together these are what a Grafana Page, two sandboxed data:
#     frames deep, needs.
#   - obscura-requests.patch: at most six requests in flight per host, as
#     browsers keep to over HTTP/1.1, the rest waiting their turn. Upstream
#     starts every request at once, and inside eryx, whose proxy allows a
#     command a bounded number of sockets, a page that starts dozens of
#     chunk loads together had them fail with "No file descriptors
#     available".
#
# It also replaces the Liberation fonts obscura embeds for screenshots.
# obscura ships Liberation 1.07.4, which is under the Liberation Fonts
# license: GPL-2.0 with a font exception. Liberation 2.1.5 is the same
# metric-compatible family under the SIL Open Font License 1.1, so the
# command stays out of the GPL namespace.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[ -f crates/obscura-js/Cargo.toml ] || { echo "patch-obscura-wasip2: not in the obscura source dir" >&2; exit 1; }

for patch in obscura-wasip2.patch obscura-lock.patch \
    obscura-text.patch obscura-css-color.patch obscura-canvas.patch \
    obscura-layout.patch obscura-web-api.patch obscura-fetch.patch \
    obscura-mask.patch obscura-frames.patch obscura-requests.patch; do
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

# SpiderMonkey, built from source for WASI, where the stand-in's build script
# looks for it (./spidermonkey: include/ and libspidermonkey.a).
#
# StarlingMonkey publishes a prebuilt one, but without the Intl API, and a
# page with no `Intl`, no `String.prototype.normalize` and no `\p{...}` in
# regular expressions mostly doesn't load. So this builds the same source,
# the Bytecode Alliance's Firefox fork at StarlingMonkey's pin, with
# spidermonkey.mozconfig: StarlingMonkey's configuration with ICU on.
#
# The checkout (about 5 GB), the object directory and cbindgen live beside
# the obscura source, not in it, so cargo never walks them.
SM_COMMIT=bb93a54a5cfce0401bade5dd3fa2b6e27e9bc63b
SM_REPO=https://github.com/bytecodealliance/firefox.git
CBINDGEN_VERSION=0.29.2
SM_DIR=spidermonkey
SM_ROOT="$(dirname "$PWD")/obscura-spidermonkey"
: "${WASI_SDK_PATH:?patch-obscura-wasip2: WASI_SDK_PATH is not set (mise run ensure-wasi-sdk)}"
SM_STAMP="$SM_COMMIT $(sha256sum "$HERE/spidermonkey.mozconfig" | cut -d' ' -f1) $(basename "$WASI_SDK_PATH") cbindgen-$CBINDGEN_VERSION"
if [ "$(cat "$SM_DIR/.stamp" 2>/dev/null)" != "$SM_STAMP" ]; then
    mkdir -p "$SM_ROOT"
    if [ "$(git -C "$SM_ROOT/src" rev-parse HEAD 2>/dev/null)" != "$SM_COMMIT" ]; then
        echo "patch-obscura-wasip2: fetching SpiderMonkey's source ($SM_COMMIT)"
        rm -rf "$SM_ROOT/src"
        git init -q "$SM_ROOT/src"
        git -C "$SM_ROOT/src" fetch -q --depth 1 "$SM_REPO" "$SM_COMMIT"
        git -C "$SM_ROOT/src" checkout -q FETCH_HEAD
    fi
    # The build needs a newer cbindgen than a host usually has.
    if [ "$("$SM_ROOT/tools/bin/cbindgen" --version 2>/dev/null)" != "cbindgen $CBINDGEN_VERSION" ]; then
        cargo install cbindgen --version "$CBINDGEN_VERSION" --locked --root "$SM_ROOT/tools" --quiet
    fi
    # Its configure step compiles Rust for WASI preview 1, whatever the lane's
    # own target is.
    if [ ! -d "$(rustc --print target-libdir --target wasm32-wasip1)" ]; then
        rustup target add wasm32-wasip1 || {
            echo "patch-obscura-wasip2: ERROR — SpiderMonkey's build needs Rust's wasm32-wasip1 target (rustup target add wasm32-wasip1)" >&2
            exit 1
        }
    fi
    echo "patch-obscura-wasip2: building SpiderMonkey with ICU for WASI"
    export SM_OBJ="$SM_ROOT/obj"
    host_cc="$(command -v clang || command -v gcc)"
    host_cxx="$(command -v clang++ || command -v g++)"
    (
        cd "$SM_ROOT/src"
        env CC="$WASI_SDK_PATH/bin/clang" CXX="$WASI_SDK_PATH/bin/clang++" AR="$WASI_SDK_PATH/bin/llvm-ar" \
            HOST_CC="$host_cc" HOST_CXX="$host_cxx" CBINDGEN="$SM_ROOT/tools/bin/cbindgen" \
            MOZCONFIG="$HERE/spidermonkey.mozconfig" MOZBUILD_STATE_PATH="$SM_ROOT/mozbuild" \
            MACH_BUILD_PYTHON_NATIVE_PACKAGE_SOURCE=none \
            python3 mach --no-interactive build > "$SM_ROOT/build.log" 2>&1
    ) || {
        tail -n 40 "$SM_ROOT/build.log" >&2
        echo "patch-obscura-wasip2: ERROR — SpiderMonkey's build failed (the log is $SM_ROOT/build.log)" >&2
        exit 1
    }
    # One library: the engine, and the objects it needs that its own archive
    # leaves out (StarlingMonkey's list, cmake/spidermonkey.cmake).
    rm -rf "$SM_DIR"
    mkdir -p "$SM_DIR"
    cp "$SM_OBJ/js/src/build/libjs_static.a" "$SM_DIR/libspidermonkey.a"
    (
        cd "$SM_OBJ"
        "$WASI_SDK_PATH/bin/llvm-ar" q "$OLDPWD/$SM_DIR/libspidermonkey.a" \
            memory/build/Unified_cpp_memory_build0.o \
            memory/mozalloc/Unified_cpp_memory_mozalloc0.o \
            mfbt/Unified_cpp_mfbt0.o \
            mfbt/Unified_cpp_mfbt1.o \
            mozglue/misc/AutoProfilerLabel.o \
            mozglue/misc/ConditionVariable_noop.o \
            mozglue/misc/Debug.o \
            mozglue/misc/Decimal.o \
            mozglue/misc/MmapFaultHandler.o \
            mozglue/misc/Mutex_noop.o \
            mozglue/misc/Now.o \
            mozglue/misc/Printf.o \
            mozglue/misc/SIMD.o \
            mozglue/misc/StackWalk.o \
            mozglue/misc/TimeStamp.o \
            mozglue/misc/TimeStamp_posix.o \
            mozglue/misc/Uptime.o \
            mozglue/static/lz4.o \
            mozglue/static/lz4frame.o \
            mozglue/static/lz4hc.o \
            mozglue/static/xxhash.o \
            third_party/fmt/Unified_cpp_third_party_fmt0.o
    )
    cp -rL "$SM_OBJ/dist/include" "$SM_DIR/include"
    # The build's configuration, which the shim is compiled with.
    cp -L "$SM_OBJ/js/src/js-confdefs.h" "$SM_DIR/include/js-confdefs.h"
    echo "$SM_STAMP" > "$SM_DIR/.stamp"
    echo "patch-obscura-wasip2: built SpiderMonkey ($SM_COMMIT)"
fi
[ -f "$SM_DIR/libspidermonkey.a" ] || { echo "patch-obscura-wasip2: ERROR — no libspidermonkey.a" >&2; exit 1; }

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
