# gzip's smoke test, sourced by clis/smoke.sh (see there). The component is
# pigz, built single-threaded; it acts as gunzip and zcat by argv[0].
mkdir -p "$WORK/rw"
cp "$WORK/data/fruit.txt" "$WORK/rw/fruit.txt"
gz() { wasmtime run --dir "$WORK/data::/data" --dir "$WORK/rw::/rw" "$OUT/component.wasm" "$@"; }
gzas() { local argv0="$1"; shift
    wasmtime run --argv0 "$argv0" --dir "$WORK/data::/data" --dir "$WORK/rw::/rw" "$OUT/component.wasm" "$@"; }

# Round trips through stdin and stdout, and its output is real gzip: the
# host's gzip reads it, and it reads the host's.
expect "$(gz -c < "$WORK/data/fruit.txt" | gz -dc)" "cherry"
expect "$(gz -9 -c /data/fruit.txt | gzip -dc)" "banana"
expect "$(gzip -c "$WORK/data/fruit.txt" | gz -d -c)" "apple"
expect "$(gzip -c "$WORK/data/fruit.txt" | gz -dc -)" "apple"
# A bigger input, across several of its blocks, comes back byte for byte.
seq 1 200000 > "$WORK/rw/big.txt"
want="$(cksum < "$WORK/rw/big.txt")"
expect "$(gz -c /rw/big.txt | gz -dc | cksum)" "$want"
expect "$(gz -11 -c /rw/big.txt | gzip -dc | cksum)" "$want"   # zopfli
expect "$(gzip -c "$WORK/rw/big.txt" | gz -dc | cksum)" "$want"
# -t tests, -l lists, -V prints the version.
gz -c /data/fruit.txt > "$WORK/rw/t.gz"
expect_status 0 gz -t /rw/t.gz
expect "$(gz -l /rw/t.gz)" "fruit.txt"
expect "$(gz -V 2>&1)" "2.8"
# Corrupt input fails.
printf 'not gzip at all\n' > "$WORK/rw/bad.gz"
if gz -dc /rw/bad.gz > /dev/null 2>&1; then echo "::error::gzip: decompressed garbage"; exit 1; fi
head -c 20 "$WORK/rw/t.gz" > "$WORK/rw/short.gz"
if gz -dc /rw/short.gz > /dev/null 2>&1; then echo "::error::gzip: decompressed a truncated file"; exit 1; fi

# In place, as gzip does: fruit.txt becomes fruit.txt.gz and back.
gz /rw/fruit.txt
[ -f "$WORK/rw/fruit.txt.gz" ] && [ ! -e "$WORK/rw/fruit.txt" ] || {
    ls -l "$WORK/rw"; echo "::error::gzip: didn't replace fruit.txt with fruit.txt.gz"; exit 1; }
expect "$(gzip -dc "$WORK/rw/fruit.txt.gz")" "cherry"
# Refuses to overwrite without -f.
cp "$WORK/rw/fruit.txt.gz" "$WORK/rw/keep.gz"
gzas gunzip /rw/fruit.txt.gz
[ -f "$WORK/rw/fruit.txt" ] && [ ! -e "$WORK/rw/fruit.txt.gz" ] || {
    ls -l "$WORK/rw"; echo "::error::gunzip: didn't restore fruit.txt"; exit 1; }
expect "$(cat "$WORK/rw/fruit.txt")" "banana"
# -k keeps the input.
gz -k /rw/fruit.txt
[ -f "$WORK/rw/fruit.txt" ] && [ -f "$WORK/rw/fruit.txt.gz" ] || {
    ls -l "$WORK/rw"; echo "::error::gzip -k: didn't keep fruit.txt"; exit 1; }
expect_status 1 gz /rw/fruit.txt < /dev/null   # fruit.txt.gz exists
expect_status 0 gz -f /rw/fruit.txt

# As zcat, it decompresses to stdout, leaving the file be.
expect "$(gzas zcat /rw/keep.gz)" "cherry"
[ -f "$WORK/rw/keep.gz" ] || { echo "::error::zcat: removed its input"; exit 1; }
expect "$(gzas gunzip -c < "$WORK/rw/keep.gz")" "apple"
