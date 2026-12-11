# mktemp's smoke test, sourced by clis/smoke.sh (see there).
mkdir -p "$WORK/tmp" "$WORK/w"
# MT_ENV, if set, is an environment variable to pass (NAME=VALUE).
mt() {
    wasmtime run ${MT_ENV:+--env "$MT_ENV"} --dir "$WORK/tmp::/tmp" --dir "$WORK/w::/w" \
        "$OUT/component.wasm" "$@"
}

# A file in /tmp by default, a directory with -d, both really created.
f="$(mt)"
expect "$f" "/tmp/tmp."
[ -f "$WORK/tmp/${f#/tmp/}" ] || { echo "::error::mktemp: $f wasn't created"; exit 1; }
d="$(mt -d)"
[ -d "$WORK/tmp/${d#/tmp/}" ] || { echo "::error::mktemp -d: $d isn't a directory"; exit 1; }
# Random names: two runs differ.
[ "$(mt)" != "$(mt)" ] || { echo "::error::mktemp: two runs gave the same name"; exit 1; }
# $TMPDIR, -p, -t, templates and --suffix.
expect "$(MT_ENV=TMPDIR=/w mt)" "/w/tmp."
expect "$(mt -p /w foo.XXXXXX)" "/w/foo."
expect "$(MT_ENV=TMPDIR=/w mt -t bar.XXXX)" "/w/bar."
expect "$(mt /w/tmpl.XXXXXXXX)" "/w/tmpl."
expect "$(mt --suffix=.log /w/s.XXXX)" ".log"
# -u only prints a name.
u="$(mt -u -p /w)"
[ ! -e "$WORK/w/${u#/w/}" ] || { echo "::error::mktemp -u created $u"; exit 1; }
# Errors: too few X's, a missing directory.
expect_status 1 mt /w/noX
expect_status 1 mt -p /nonexistent
