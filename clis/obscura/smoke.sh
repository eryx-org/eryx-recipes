# obscura's smoke test, sourced by clis/smoke.sh (see there).
expect "$(wasmtime run "$OUT/component.wasm" --version)" "obscura 0.1.0"

# A page whose text and title only its script produces.
cat > "$WORK/data/page.html" <<'HTML'
<!doctype html><title>static</title><body><p id="p">from markup</p>
<script>
document.title = "scripted";
document.getElementById("p").textContent = [3, 1, 2].sort().join("-") + " from script";
Promise.resolve().then(() => setTimeout(() => document.body.append("timer ran"), 10));
</script>
<script type="module">document.body.append(" module ran");</script>
HTML
page=(wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" fetch --quiet file:///data/page.html)
text="$("${page[@]}" --dump text)"
expect "$text" "1-2-3 from script"
expect "$text" "timer ran"
expect "$text" "module ran"
expect "$("${page[@]}" --eval 'document.title + "/" + typeof fetch')" "scripted/function"
expect "$("${page[@]}" --dump html)" '<p id="p">1-2-3 from script</p>'

# A screenshot is a PNG of the default viewport, 1280 by 720.
"${page[@]}" --screenshot /data/page.png > /dev/null
expect "$(od -An -tx1 -N24 "$WORK/data/page.png" | tr -d ' \n')" "89504e470d0a1a0a0000000d4948445200000500000002d0"

# Over the network, with TLS: the certificates are built in.
expect "$(wasmtime run -S inherit-network -S allow-ip-name-lookup "$OUT/component.wasm" \
    fetch --quiet https://example.com --dump text)" "documentation examples"

# WASI has no child processes for scrape's workers.
expect_status 1 wasmtime run "$OUT/component.wasm" scrape --quiet https://example.com
