#!/usr/bin/env bash
# Patch sd for the wasm32-wasip2 Rust lane. Run from the sd source dir by
# the eryx-build Rust lane (manifest `vendor_patch`). Idempotent.
#
# sd's pinned Cargo.lock predates wasip2 support in two transitive deps:
#   - tempfile 3.8.0  uses std::os::wasi directly (gated behind the unstable
#     `wasip2` library feature) — 3.27.0 builds clean on wasip2.
#   - rustix 0.38.20  (via terminal_size → clap) likewise — 0.38.44 is fine.
# RUSTC_BOOTSTRAP=1 alone can't help: it enables nightly features but the crate
# source must still opt in with `#![feature(wasip2)]`, which we can't add to a
# registry crate. The fix is to advance the lockfile to versions that compile on
# wasip2 with the stable toolchain.
#
# The whole advanced lockfile is committed beside this script (Cargo.lock) and
# copied in. `cargo update --precise` pins only the crate it names, so the new
# dependencies tempfile 3.27.0 brings in (getrandom 0.4, rustix 1.x, ...) would
# otherwise resolve to whatever crates.io has newest at build time, and the
# component would change from one build to the next. The committed lock was
# made with `cargo update -p rustix@0.38 --precise 0.38.44` and
# `cargo update -p tempfile --precise 3.27.0`, then getrandom 0.4 held at
# 0.4.3 (what 1.1.0-r.8 was built with). Remake it the same way when the pin
# moves, and update UPSTREAM_LOCK.
#
# It also gives sd-cli the licence field it's missing (below).
set -euo pipefail

[ -f Cargo.lock ] || { echo "patch-sd-wasip2: Cargo.lock not found (wrong dir?)" >&2; exit 1; }

dir=$(cd "$(dirname "$0")" && pwd)
# sha256 of upstream's Cargo.lock at the pinned commit, which the committed
# lock was made from.
UPSTREAM_LOCK=f39a765ca39112eab6341fb8375681f59ced014c0e0a4a1c772f6fd62318b9e2
have=$(sha256sum Cargo.lock | cut -d' ' -f1)
if [ "$have" != "$(sha256sum "$dir/Cargo.lock" | cut -d' ' -f1)" ]; then
    [ "$have" = "$UPSTREAM_LOCK" ] || {
        echo "patch-sd-wasip2: ERROR — upstream's Cargo.lock isn't the one $dir/Cargo.lock was made from (sha256 $have); remake it" >&2
        exit 1
    }
    cp "$dir/Cargo.lock" Cargo.lock
    echo "patch-sd-wasip2: lockfile advanced (rustix 0.38.44, tempfile 3.27.0)"
fi

# sd-cli, the package that builds the `sd` binary, doesn't declare the
# workspace's MIT licence, so the third-party notices can't tell what it is
# (#834). Declare it.
if ! grep -q '^license' sd-cli/Cargo.toml; then
    perl -0pi -e 's/^(edition\.workspace = true)$/$1\nlicense.workspace = true/m' sd-cli/Cargo.toml
    grep -q '^license.workspace = true' sd-cli/Cargo.toml || {
        echo "patch-sd-wasip2: ERROR — failed to add sd-cli's licence (upstream changed?)" >&2
        exit 1
    }
    echo "patch-sd-wasip2: sd-cli declares the workspace licence"
fi
