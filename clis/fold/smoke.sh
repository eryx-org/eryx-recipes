# fold's smoke test, sourced by clis/smoke.sh (see there).
fw() { printf 'the quick brown fox jumps\n' | wasmtime run "$OUT/component.wasm" "$@"; }
# -w breaks at the width, -s at the last space before it, -b counts bytes.
expect "$(fw -w 10 | tr '\n' '|')" "the quick |brown fox |jumps|"
expect "$(fw -s -w 10 | tr '\n' '|')" "the quick |brown fox |jumps|"
expect "$(fw -s -w 8 | tr '\n' '|')" "the |quick |brown |fox |jumps|"
expect "$(printf 'h\303\251llo\n' | wasmtime run "$OUT/component.wasm" -b -w 3 | od -An -c | tr -s ' ')" " h 303 251 \n l l o \n"
# A file, and a last line with no newline isn't lost.
expect "$(wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" -w 3 /data/fruit.txt | head -2 | tr '\n' '|')" "ban|ana|"
expect "$(printf 'abcdefgh' | wasmtime run "$OUT/component.wasm" -w 3 | tr '\n' '|')" "abc|def|gh"
expect_status 1 wasmtime run "$OUT/component.wasm" /nope
