# du's smoke test, sourced by clis/smoke.sh (see there).
duw() { wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" "$@"; }
# fruit.txt is 20 bytes; add 3072 and 100 more, a level and two down.
mkdir -p "$WORK/data/sub/deeper"
head -c 3072 /dev/zero > "$WORK/data/sub/big.bin"
head -c 100 /dev/zero > "$WORK/data/sub/deeper/small.bin"
tab=$'\t'
# Apparent sizes, in bytes (directories themselves count as nothing).
expect "$(duw -b /data/fruit.txt)" "20${tab}/data/fruit.txt"
expect "$(duw -sb /data)" "3192${tab}/data"
expect "$(duw -s --apparent-size --block-size=1 /data)" "3192${tab}/data"
expect "$(duw -sh --apparent-size /data/sub/big.bin)" "3.0K${tab}/data/sub/big.bin"
# Without --apparent-size, each file is its size in 512-byte blocks, rounded
# up (WASI has no block counts): 1 + 6 + 1 blocks, 4 KiB.
expect "$(duw -s /data)" "4${tab}/data"
expect "$(duw -sh /data)" "4.0K${tab}/data"
# Every directory, to a depth, with -a's files, and a grand total.
out="$(duw -b /data)"
expect "$out" "100${tab}/data/sub/deeper"
expect "$out" "3172${tab}/data/sub"
out="$(duw -b -d 1 /data)"
expect "$out" "3172${tab}/data/sub"
if grep -q deeper <<< "$out"; then echo "::error::du: -d 1 went deeper"; exit 1; fi
expect "$(duw -b --max-depth=0 /data)" "3192${tab}/data"
expect "$(duw -ab /data)" "3072${tab}/data/sub/big.bin"
expect "$(duw -cb /data/fruit.txt /data/sub)" "3192${tab}total"
expect "$(duw -sb /data/fruit.txt /data/sub | tr '\n' ' ')" "20${tab}/data/fruit.txt 3172${tab}/data/sub"
expect "$(duw -b --exclude='*.bin' /data)" "20${tab}/data"
# A missing file is an error, after what could be counted.
expect_status 1 duw /data/nope
