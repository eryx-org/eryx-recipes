# tar's smoke test, sourced by clis/smoke.sh (see there).
# $WORK is mounted at /w, so paths inside tar are /w/...
tarw() { wasmtime run --dir "$WORK::/w" "$OUT/component.wasm" "$@"; }
expect "$(tarw --version)" "bsdtar 3.8.11"
expect "$(tarw --version)" "zlib/1.3.1"

# Create, list and extract, with relative paths under -C.
mkdir -p "$WORK/data/sub"
printf 'nested\n' > "$WORK/data/sub/deep.txt"
tarw -C /w -cf /w/out.tar data
expect "$(tarw -tf /w/out.tar)" "data/fruit.txt"
expect "$(tarw -tf /w/out.tar)" "data/sub/deep.txt"
mkdir "$WORK/x"
tarw -C /w/x -xf /w/out.tar
cmp "$WORK/data/fruit.txt" "$WORK/x/data/fruit.txt"
cmp "$WORK/data/sub/deep.txt" "$WORK/x/data/sub/deep.txt"
# The host's tar reads what it wrote.
expect "$(tar -tf "$WORK/out.tar")" "data/sub/deep.txt"
expect "$(tarw -xOf /w/out.tar data/fruit.txt)" "cherry"
expect "$(tarw -tvf /w/out.tar data/fruit.txt)" "data/fruit.txt"
# WASI gives no permission bits; they default to 0644 and 0755, not 0000.
expect "$(tarw -tvf /w/out.tar data/fruit.txt)" "-rw-r--r--"
expect "$(tarw -tvf /w/out.tar data/sub/)" "drwxr-xr-x"

# gzip through the linked zlib: -z, and reading it without -z.
tarw -C /w -czf /w/out.tgz data
gzip -t "$WORK/out.tgz"
expect "$(tar -tzf "$WORK/out.tgz")" "data/fruit.txt"
expect "$(tarw -tf /w/out.tgz)" "data/fruit.txt"
mkdir "$WORK/z"
tarw -C /w/z -xzf /w/out.tgz
cmp "$WORK/data/fruit.txt" "$WORK/z/data/fruit.txt"
# ...and one the host's tar and gzip made.
tar -C "$WORK" -czf "$WORK/host.tgz" data
expect "$(tarw -tzf /w/host.tgz)" "data/sub/deep.txt"

# -s rewrites names (wasi-libc's regex), and other formats.
expect "$(tarw -C /w -cf - -s '/^data/renamed/' data | tar -tf -)" "renamed/fruit.txt"
tarw -C /w --format ustar -cf /w/out.ustar data
expect "$(tarw -tvf /w/out.ustar)" "data/fruit.txt"
tarw -C /w --format zip -cf /w/out.zip data
expect "$(tarw -tf /w/out.zip)" "data/fruit.txt"

# Errors come through as tar's exit statuses.
expect_status 1 tarw -tf /w/no-such.tar
expect_status 1 tarw --no-such-flag
# External filter programs need fork or posix_spawn, which WASI hasn't.
expect_status 1 tarw -C /w --use-compress-program cat -cf /w/prog.tar data
