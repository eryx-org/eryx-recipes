# SPDX-License-Identifier: GPL-3.0-or-later
# which's smoke test, sourced by clis/smoke.sh (see there).
# Two PATH directories, mounted as /bin and /usr/bin: ls in both, fruit only in
# the second, and a file that's a directory in the first. WASI has no modes, so
# every regular file counts as executable (patches/which-wasi.patch).
mkdir -p "$WORK/bin" "$WORK/usr-bin" "$WORK/bin/notacmd"
: > "$WORK/bin/ls"
: > "$WORK/usr-bin/ls"
cp "$WORK/data/fruit.txt" "$WORK/usr-bin/fruit"
whichw() {
    wasmtime run --dir "$WORK/bin::/bin" --dir "$WORK/usr-bin::/usr/bin" \
        --env PATH=/bin:/usr/bin "$OUT/component.wasm" "$@"
}
expect "$(whichw --version)" "GNU which v2.23"
# The first match on PATH, then every match with -a.
out="$(whichw ls)"
expect "$out" "/bin/ls"
[ "$out" = /bin/ls ] || { echo "::error::$NAME: expected only /bin/ls, got '$out'"; exit 1; }
out="$(whichw -a ls)"
expect "$out" "/usr/bin/ls"
[ "$(printf '%s\n' "$out" | wc -l)" = 2 ] || { echo "::error::$NAME: -a should find ls twice"; exit 1; }
# Several names at once, in order.
expect "$(whichw fruit ls)" "/usr/bin/fruit"
# A directory isn't a command, and a missing name exits 1 (with the others
# still printed).
expect_status 1 whichw notacmd
expect_status 1 whichw no-such-command
expect "$(whichw ls no-such-command 2>/dev/null || true)" "/bin/ls"
expect_status 0 whichw fruit ls
# A name with a slash is checked as a path, not looked up.
expect "$(whichw /usr/bin/fruit)" "/usr/bin/fruit"
