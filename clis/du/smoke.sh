# du's smoke test, sourced by clis/smoke.sh (see there).
duw() { wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" "$@" 2>&1; }
mkdir -p "$WORK/data/sub/deeper"
head -c 5000 /dev/zero > "$WORK/data/sub/big"
head -c 100 /dev/zero > "$WORK/data/sub/deeper/small"
# Disk usage is the apparent size in 512-byte blocks: 5000 bytes is 10 blocks,
# 5 KiB; fruit.txt's 20 bytes are one block, shown as 1 KiB.
expect "$(duw /data/sub/big)" "5	/data/sub/big"
expect "$(duw -h /data/sub/big)" "5.0K	/data/sub/big"
expect "$(duw --apparent-size -h /data/sub/big)" "4.9K	/data/sub/big"
expect "$(duw -b /data/sub/big)" "5000	/data/sub/big"
expect "$(duw -bc /data/sub/big /data/fruit.txt)" "5020	total"
# -s and -d: one line for -s and -d 0, none deeper than -d 1.
expect "$(duw -s /data | wc -l)" 1
expect "$(duw -d 0 /data | cut -f2)" "/data"
out="$(duw -d 1 /data)"
expect "$out" "	/data/sub"
if grep -q deeper <<< "$out"; then echo "::error::du: -d 1 went deeper"; exit 1; fi
expect "$(duw -a /data | grep -c small)" 1
expect_status 1 wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" /data/missing
