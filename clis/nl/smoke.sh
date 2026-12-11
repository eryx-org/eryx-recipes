# nl's smoke test, sourced by clis/smoke.sh (see there).
nlw() { wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" "$@"; }
tab=$'\t'
# Defaults: body lines numbered if not empty, width 6, right-aligned, a tab.
expect "$(nlw /data/fruit.txt)" "     1${tab}banana"
expect "$(nlw /data/fruit.txt)" "     3${tab}cherry"
# Blank lines aren't numbered by default, and are with -b a (from stdin).
out="$(printf 'a\n\nb\n' | nlw)"
expect "$out" "     2${tab}b"
out="$(printf 'a\n\nb\n' | nlw -b a)"
expect "$out" "     3${tab}b"
expect "$out" "     2${tab}"
# -n, -w and -s.
expect "$(nlw -n ln -w 3 -s ': ' /data/fruit.txt)" "2  : apple"
expect "$(nlw -n rz -w 4 /data/fruit.txt)" "0003${tab}cherry"
# -b p uses the regex crate.
out="$(nlw -b 'p^c' /data/fruit.txt)"
expect "$out" "     1${tab}cherry"
if grep -q "1${tab}banana" <<< "$out"; then echo "::error::nl: -b p numbered a non-matching line"; exit 1; fi
# -v and -i.
expect "$(nlw -v 10 -i 5 /data/fruit.txt)" "    20${tab}cherry"
expect_status 1 nlw /data/missing.txt
