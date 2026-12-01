#!/usr/bin/env bash
# Patch swc for the wasm32-wasip2 Rust lane. Run from the swc source dir by
# the eryx-build Rust lane (manifest `vendor_patch`). Idempotent.
#
# - swc's .cargo/config.toml gives every target `-Zshare-generics=y`, a
#   nightly-only flag (swc pins a nightly in rust-toolchain) that only speeds
#   up its builds. The lane's pinned stable rustc refuses it, so drop it from
#   [build]; the per-target tables don't apply to wasm32-wasip2.
# - swc parallelises through par-core, which the swc binary (bindings/swc_cli,
#   and the swc_cli_impl it calls) backs with chili. chili's pool starts its
#   workers with thread::spawn, which wasip2 doesn't have, so the first
#   par_core::join (compiling two files, say) panics. On WASI (only: other
#   targets build as upstream) back it with rayon instead: rayon-core falls
#   back to running everything on the current thread when it can't spawn
#   one. rayon and rayon-core are already par-core's (optional) dependencies
#   in Cargo.lock, so it still builds --locked. par-core's `parallel` stays
#   on, as swc_ecma_utils' `concurrent` turns it on anyway.
set -euo pipefail

config=.cargo/config.toml
[ -f "$config" ] && [ -f crates/swc_cli_impl/Cargo.toml ] || { echo "patch-swc-wasip2: swc sources not found (wrong dir?)" >&2; exit 1; }

# replace FILE OLD NEW: replace the one literal occurrence of OLD with NEW,
# failing if OLD isn't there exactly once (upstream changed).
replace() {
    OLD="$2" NEW="$3" perl -0pi -e '
        my ($o, $n) = ($ENV{OLD}, $ENV{NEW});
        my $count = () = /\Q$o\E/g;
        die "patch-swc-wasip2: ERROR: expected one match in $ARGV, found $count:\n$o\n" unless $count == 1;
        s/\Q$o\E/$n/;
    ' "$1"
}

if grep -q 'eryx: no -Zshare-generics' "$config"; then
    echo "patch-swc-wasip2: already applied"
    exit 0
fi

replace "$config" \
    $'rustflags    = ["-Zshare-generics=y"]\n' \
    $'# eryx: no -Zshare-generics (nightly-only) for the stable toolchain\n'

# par-core's backend: chili off WASI, rayon on it, in both crates.
for toml in bindings/swc_cli/Cargo.toml crates/swc_cli_impl/Cargo.toml; do
    perl -0pi -e '
        my $count = s/^par-core\s*=\s*\{ workspace = true, features = \["chili"\] \}\n//mg;
        die "patch-swc-wasip2: ERROR: expected one chili par-core dependency in $ARGV, found $count\n" unless $count == 1;
    ' "$toml"
    cat >> "$toml" <<'EOF'

# eryx: wasi has no threads for chili's pool; rayon falls back to this one.
[target.'cfg(not(target_os = "wasi"))'.dependencies]
par-core = { workspace = true, features = ["chili"] }

[target.'cfg(target_os = "wasi")'.dependencies]
par-core = { workspace = true, features = ["rayon"] }
EOF
done

echo "patch-swc-wasip2: applied (no -Zshare-generics; par-core on rayon on wasi)"
