# nl's smoke test, sourced by clis/smoke.sh (see there).
nl() { wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" "$@"; }
printf 'one\n\ntwo\n' > "$WORK/data/gap.txt"
expect "$(nl /data/fruit.txt)" "     2	apple"
# Blank lines are skipped by default, numbered with -ba.
expect "$(nl /data/gap.txt)" "     2	two"
expect "$(nl -ba /data/gap.txt)" "     3	two"
expect "$(nl -n rz -w 3 -s ': ' /data/fruit.txt)" "003: cherry"
expect "$(printf 'x\n' | wasmtime run "$OUT/component.wasm" -n ln)" "1     	x"
expect_status 1 nl /data/missing.txt
