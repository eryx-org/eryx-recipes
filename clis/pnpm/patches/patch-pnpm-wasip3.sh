#!/usr/bin/env bash
# Patch pnpm for the wasm32-wasip3 (cooperative threads) Rust lane. Run from
# the pnpm source dir by the eryx-build Rust lane (manifest `vendor_patch`).
# Idempotent.
#
# pnpm's own wasm build (`wasm32-wasip1-threads`, for StackBlitz
# WebContainers) imports two modules from a Node.js supervisor: `pnpm_host`
# (network, processes, terminal) and `pnpm_fs` (what WASI preview 1 can't
# do). A sandbox has no supervisor, so this replaces their declarations in
# pnpm-webcontainer-sys with implementations in the guest (../shim), over
# sockets and wasi-libc. Everything above that crate builds as upstream.
#
# eryx's child proxy is `$HTTPS_PROXY` plus a CA in `$SSL_CERT_FILE`, which
# pnpm reads and hands to its HTTP client. The WebContainer client refuses
# both (a browser owns its proxy and trust store); the shim's client honours
# the same two variables itself, so the patch accepts them and drops them.
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
sys=pnpm/crates/webcontainer-sys
client=pnpm/crates/http/src/client.rs
network=pnpm/crates/network/src/client_builder.rs
for f in "$sys/Cargo.toml" "$sys/src/pnpm_host.rs" "$sys/src/pnpm_fs.rs" "$client" "$network" pnpm/crates/cli/src/lib.rs; do
    [ -f "$f" ] || { echo "patch-pnpm-wasip3: $f not found (wrong dir?)" >&2; exit 1; }
done

# The shim is copied every time, so editing it takes effect on a rebuild.
cp "$dir/../shim/pnpm_host.rs" "$dir/../shim/pnpm_fs.rs" "$sys/src/"

if grep -q 'eryx: wasip3' "$sys/Cargo.toml"; then
    echo "patch-pnpm-wasip3: already applied"
    exit 0
fi

# replace FILE OLD NEW: replace the one literal occurrence of OLD with NEW,
# failing if OLD isn't there exactly once (upstream changed).
replace() {
    OLD="$2" NEW="$3" perl -0pi -e '
        my ($o, $n) = ($ENV{OLD}, $ENV{NEW});
        my $count = () = /\Q$o\E/g;
        die "patch-pnpm-wasip3: ERROR: expected one match in $ARGV, found $count:\n$o\n" unless $count == 1;
        s/\Q$o\E/$n/;
    ' "$1"
}

# The shim's dependencies. ureq is new to the workspace (and brings ring),
# so Cargo.lock changes too: see the end of this script.
replace "$sys/Cargo.toml" $'\n[lints]\n' $'
# eryx: wasip3. What the in-guest host (src/pnpm_host.rs, src/pnpm_fs.rs) uses.
[target.\'cfg(target_family = "wasm")\'.dependencies]
libc = { workspace = true }
serde_json = { workspace = true }
ureq = { version = "=3.5.2", default-features = false, features = ["rustls", "gzip"] }

[lints]
'

replace "$client" $'    pub fn proxy(mut self, _proxy: Proxy) -> Self {
        self.unsupported = Some("Explicit HTTP proxy configuration");
        self
    }' $'    // eryx: the in-guest host takes the proxy from the environment itself.
    pub fn proxy(self, _proxy: Proxy) -> Self {
        self
    }'
replace "$client" $'    pub fn add_root_certificate(mut self, certificate: Certificate) -> Self {
        drop(certificate.into_der());
        self.unsupported = Some("Custom TLS trust roots");
        self
    }
    pub fn tls_certs_only(mut self, _certificates: impl IntoIterator<Item = Certificate>) -> Self {
        self.unsupported = Some("Custom TLS trust roots");
        self
    }' $'    // eryx: the in-guest host trusts `$SSL_CERT_FILE` itself.
    pub fn add_root_certificate(self, certificate: Certificate) -> Self {
        drop(certificate.into_der());
        self
    }
    pub fn tls_certs_only(self, _certificates: impl IntoIterator<Item = Certificate>) -> Self {
        self
    }'

# Each thread is a fiber in the host, and a store may have 64 (see
# shim/pnpm_host.rs). tokio would grow its blocking pool (`tokio::fs`,
# `spawn_blocking`) to 512 threads, one per file being written; cooperative
# threads never run in parallel anyway, so a few do the same work.
replace pnpm/crates/cli/src/lib.rs $'                tokio::runtime::Builder::new_multi_thread()
                    .enable_all()' $'                tokio::runtime::Builder::new_multi_thread()
                    .max_blocking_threads(if cfg!(target_family = "wasm") { 24 } else { 512 })
                    .enable_all()'

# A sandbox's network policy allows an execution only so many connections at
# once (eryx's default is 10, with as many again waiting; past that they're
# refused, and pnpm retries each after 10 s). Natively pnpm runs at least 64
# requests at a time. `networkConcurrency` in pnpm-workspace.yaml still
# overrides this default, for a sandbox that allows more or fewer.
replace "$network" $'    max_workers.saturating_mul(3).clamp(64, 96)\n' $'    if cfg!(target_family = "wasm") {
        return 8;
    }
    max_workers.saturating_mul(3).clamp(64, 96)\n'

# Upstream's supervisor describes the host in `PNPM_WASM_*` variables, and
# pnpm stops without them. The shim fills in the ones nobody set (see
# set_default_environment), before pnpm reads the first.
replace pnpm/crates/cli/Cargo.toml $'pnpm-wasm-host = { path = "../wasm-host" }\n' $'pnpm-wasm-host = { path = "../wasm-host" }
pnpm-webcontainer-sys = { workspace = true }\n'
replace pnpm/crates/cli/src/lib.rs $'fn initialize_wasm_paths() -> std::io::Result<()> {\n' $'fn initialize_wasm_paths() -> std::io::Result<()> {
    pnpm_webcontainer_sys::pnpm_host::set_default_environment();\n'

# Cargo.lock for the dependencies added above (ureq and what it brings), so
# the lane's `--locked` build is of pinned versions. To regenerate after a
# pnpm bump: delete this step's patch, build once without --locked, and
# `git diff Cargo.lock > Cargo.lock.patch` in the source dir.
patch -p1 --no-backup-if-mismatch < "$dir/Cargo.lock.patch"

