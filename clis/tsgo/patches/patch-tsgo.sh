#!/usr/bin/env bash
# Patches typescript-go for wasip3/wasm32. Run from the typescript-go
# directory after `go mod vendor`. Idempotent: these change typescript-go's
# own sources, which stay in the checkout between builds.
set -euo pipefail

echo "=== Case sensitivity without os.Executable ==="
# osvfs decides at init whether the file system is case-sensitive by
# stat'ing its own executable with the case swapped. It skips that on wasm,
# but only by GOARCH == "wasm" (js and wasip1), and the wasip3 fork's arch is
# wasm32, where os.Executable isn't implemented: every run panicked at init.
# Treat wasm32 like wasm (case-sensitive, as the paths eryx's sandboxes
# present are). Fails if the check moves, so a new version can't skip this.
f=internal/vfs/osvfs/os.go
if ! grep -qF 'strings.HasPrefix(runtime.GOARCH, "wasm")' "$f"; then
    if [ "$(grep -cF 'if runtime.GOARCH == "wasm" {' "$f")" != 1 ]; then
        echo "$f: no single 'if runtime.GOARCH == \"wasm\" {' to change" >&2
        exit 1
    fi
    sed -i 's|if runtime.GOARCH == "wasm" {|if strings.HasPrefix(runtime.GOARCH, "wasm") {|' "$f"
fi
