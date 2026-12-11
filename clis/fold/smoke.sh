# fold's smoke test, sourced by clis/smoke.sh (see there).
foldw() { wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" "$@"; }
# -w: hard wrap at the width.
expect "$(printf 'abcdefghij\n' | foldw -w 4 | tr '\n' ' ')" "abcd efgh ij "
expect "$(printf 'abcdefghij\n' | foldw --width=3 | tr '\n' ' ')" "abc def ghi j "
# -s: break after the last blank within the width.
expect "$(printf 'the quick brown fox\n' | foldw -s -w 10 | tr '\n' '|')" "the quick |brown fox|"
# The default width is 80.
long="$(printf 'x%.0s' $(seq 1 100))"
expect "$(printf '%s\n' "$long" | foldw | head -n 1 | wc -c | tr -d ' ')" "81"
# -b counts bytes: "é" is two, so 4 bytes is two of them.
expect "$(printf 'éééé\n' | foldw -b -w 4 | tr '\n' ' ')" "éé éé "
# Tabs advance to the next multiple of 8 columns without -b.
expect "$(printf 'a\tbcdefghij\n' | foldw -w 10 | tr '\n' '|')" "a	bc|defghij|"
# A file argument, read through the preopened dir.
expect "$(foldw -w 3 /data/fruit.txt | tr '\n' ' ')" "ban ana app le che rry "
# A missing file fails, and a bad width is a usage error.
expect_status 1 foldw /data/missing.txt
if foldw -w abc < /dev/null 2>/dev/null; then
    echo "::error::fold: -w abc succeeded"; exit 1
fi
