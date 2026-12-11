# mktemp's smoke test, sourced by clis/smoke.sh (see there).
# The guest's /tmp is $WORK/tmp and its /data $WORK/data; host() maps a path
# mktemp printed back to the host's.
mkdir -p "$WORK/tmp"
mt() { wasmtime run --dir "$WORK/tmp::/tmp" --dir "$WORK/data::/data" "$OUT/component.wasm" "$@"; }
host() { case "$1" in /tmp/*) echo "$WORK/tmp/${1#/tmp/}" ;; /data/*) echo "$WORK/data/${1#/data/}" ;; *) echo "$1" ;; esac; }
is_file() { [ -f "$(host "$1")" ] || { echo "::error::mktemp: $1 isn't a file"; exit 1; }; }
is_dir() { [ -d "$(host "$1")" ] || { echo "::error::mktemp: $1 isn't a directory"; exit 1; }; }

# No TMPDIR: a file in /tmp, named tmp.XXXXXXXXXX.
f="$(mt)"
expect "$f" "/tmp/tmp."
is_file "$f"
# -d: a directory.
d="$(mt -d)"
expect "$d" "/tmp/tmp."
is_dir "$d"
# Two calls give two names.
[ "$(mt -u)" != "$(mt -u)" ] || { echo "::error::mktemp: two names were the same"; exit 1; }
# TMPDIR is honoured, and -p/--tmpdir overrides it.
f="$(wasmtime run --dir "$WORK/tmp::/tmp" --dir "$WORK/data::/data" --env TMPDIR=/data "$OUT/component.wasm")"
expect "$f" "/data/tmp."
is_file "$f"
d="$(mt -d -p /data)"
expect "$d" "/data/tmp."
is_dir "$d"
f="$(mt --tmpdir=/data build.XXXXXX)"
expect "$f" "/data/build."
is_file "$f"
# A template, with a suffix, relative to the current directory.
f="$(mt /data/run-XXXXXX.log)"
expect "$f" "/data/run-"
expect "$f" ".log"
is_file "$f"
# -t: the template's put in the temp dir.
d="$(mt -d -t job.XXXX)"
expect "$d" "/tmp/job."
is_dir "$d"
# --dry-run (-u) names one without making it.
f="$(mt -u)"
[ ! -e "$(host "$f")" ] || { echo "::error::mktemp: -u created $f"; exit 1; }
# Too few Xs, and a directory that isn't there, fail.
expect_status 1 mt /tmp/fooXX
expect_status 1 mt -p /data/nope
