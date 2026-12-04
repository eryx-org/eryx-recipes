# obscura's smoke test, sourced by clis/smoke.sh (see there).
expect "$(wasmtime run "$OUT/component.wasm" --version)" "obscura 0.1.0"

# A page whose text and title only its script produces.
cat > "$WORK/data/page.html" <<'HTML'
<!doctype html><title>static</title><body><p id="p">from markup</p>
<script>
document.title = "scripted";
document.getElementById("p").textContent = [3, 1, 2].sort().join("-") + " from script";
Promise.resolve().then(() => setTimeout(() => document.body.append("timer ran"), 10));
setTimeout(() => document.body.append("never"), 1e30);
window.sharedRuns = 0;
</script>
<script type="module" src="entry.js"></script>
<script type="module" src="shared.js"></script>
<script type="module">
await import("./shared.js");
document.body.append(" module ran, shared ran " + window.sharedRuns + " time(s)");
</script>
HTML
# shared.js is one module however it is reached: as entry.js's import, as a
# script of its own, and through import().
echo 'import "./shared.js";' > "$WORK/data/entry.js"
echo 'window.sharedRuns++;' > "$WORK/data/shared.js"
page=(wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" fetch --quiet file:///data/page.html)
text="$("${page[@]}" --dump text)"
expect "$text" "1-2-3 from script"
expect "$text" "timer ran"
expect "$text" "module ran, shared ran 1 time(s)"
expect "$("${page[@]}" --eval 'document.title + "/" + typeof fetch')" "scripted/function"
expect "$("${page[@]}" --dump html)" '<p id="p">1-2-3 from script</p>'

# The engine has ICU: Intl, normalize and Unicode property escapes.
expect "$("${page[@]}" --eval 'new Intl.NumberFormat("de-DE").format(1234.5) + "/" + "e\u0301".normalize("NFC").length + "/" + /^\p{L}+$/u.test("été")')" "1.234,5/1/true"

# The 2D canvas draws: a clipped, translated Path2D fills where it should and
# nowhere else, and text has a width that grows with it.
expect "$("${page[@]}" --eval '(() => {
  const c = document.createElement("canvas"); c.width = 40; c.height = 40;
  const x = c.getContext("2d");
  x.beginPath(); x.rect(0, 0, 20, 40); x.clip();
  x.translate(10, 10); x.fillStyle = "#ff0000";
  const p = new Path2D(); p.rect(0, 0, 20, 20); x.fill(p);
  const at = (px, py) => Array.from(x.getImageData(px, py, 1, 1).data).join(",");
  return [at(15, 15), at(25, 15), at(5, 5), x.measureText("wide text").width > x.measureText("w").width].join(" ");
})()')" "255,0,0,255 0,0,0,0 0,0,0,0 true"
# A corner rounded with arcTo is cut off outside the arc and filled inside it.
expect "$("${page[@]}" --eval '(() => {
  const c = document.createElement("canvas"); c.width = 40; c.height = 40;
  const x = c.getContext("2d");
  x.moveTo(0, 0); x.arcTo(20, 0, 20, 20, 10); x.lineTo(20, 20); x.lineTo(0, 20); x.closePath();
  x.fillStyle = "#0000ff"; x.fill();
  const at = (px, py) => Array.from(x.getImageData(px, py, 1, 1).data).join(",");
  return [at(19, 1), at(16, 3), at(5, 15)].join(" ");
})()')" "0,0,0,0 0,0,255,255 0,0,255,255"
# A path added to itself, and a path string with numbers after its close,
# both end.
expect "$("${page[@]}" --eval '(() => {
  const p = new Path2D("M0 0 L10 0 Z 1 2"); p.addPath(p);
  return "ended";
})()')" "ended"

# The rows of a data grid are subgrids of its fixed columns.
cat > "$WORK/data/grid.html" <<'HTML'
<!doctype html><style>
body { margin: 0 }
.grid { display: grid; grid-template-columns: 100px 100px 100px; width: 300px }
.row { display: grid; grid-column: 1 / -1; grid-template: subgrid / subgrid }
</style>
<div class="grid">
<div class="row"><div>a long first cell</div><div id="second">b</div><div id="third">c</div></div>
</div>
HTML
expect "$(wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" fetch --quiet file:///data/grid.html \
    --eval '["second", "third"].map((id) => document.getElementById(id).getBoundingClientRect().left).join(",")')" "100,200"

# Headers takes a list of pairs.
expect "$("${page[@]}" --eval 'new Headers([["X-A", "1"], ["x-b", "2"]]).get("x-a") + new Headers([["X-A", "1"], ["x-b", "2"]]).get("X-B")')" "12"

# The response as it came, to stdout.
expect "$("${page[@]}" --dump original)" '<p id="p">from markup</p>'

# A screenshot is a PNG of the default viewport, 1280 by 720, and with
# --dump the same load prints the page too.
expect "$("${page[@]}" --screenshot /data/page.png --dump text)" "1-2-3 from script"
expect "$(od -An -tx1 -N24 "$WORK/data/page.png" | tr -d ' \n')" "89504e470d0a1a0a0000000d4948445200000500000002d0"
# Without --dump it prints nothing (expect matches substrings: bracketed).
expect "[$(( $("${page[@]}" --screenshot /data/page.png | wc -c) ))]" "[0]"

# With OBSCURA_SCRIPT_CACHE_DIR, scripts and modules of 16 KiB or more load
# from what an earlier run compiled, and behave as they did from source:
# their functions' text and their URLs in stack traces too.
mkdir -p "$WORK/data/cache"
filler="$(head -c 20000 /dev/zero | tr '\0' ' ')"
printf 'function big(n) { return n * 2; }\nfunction boom() { throw new Error("boom"); }\n/*%s*/\nwindow.fromBig = big(21);\n' "$filler" > "$WORK/data/big.js"
printf 'export const twice = (n) => n * 2;\n/*%s*/\nwindow.fromModule = twice(4);\n' "$filler" > "$WORK/data/big.mjs"
cat > "$WORK/data/cached.html" <<'HTML'
<!doctype html><script src="big.js"></script><script type="module" src="big.mjs"></script>
HTML
cached=(wasmtime run --dir "$WORK/data::/data" --env OBSCURA_SCRIPT_CACHE_DIR=/data/cache "$OUT/component.wasm"
    fetch --quiet file:///data/cached.html --eval)
probe='[fromBig, fromModule, big.toString(), (() => { try { boom(); } catch (e) { return /big\.js:2/.test(e.stack) || e.stack; } })()].join("|")'
want="42|8|function big(n) { return n * 2; }|true"
expect "[$("${cached[@]}" "$probe")]" "[$want]"
# (obscura's own bootstrap script is one more.)
expect "entries: $(ls "$WORK/data/cache" | wc -l | tr -d ' ')" "entries: 3"
expect "[$("${cached[@]}" "$probe")]" "[$want]"
# A damaged entry is compiled afresh.
for entry in "$WORK/data/cache"/*; do printf 'damaged' > "$entry"; done
expect "[$("${cached[@]}" "$probe")]" "[$want]"

# --max-wait raises the settle's cap but still returns once the page is
# quiet: a fixed 60-second wait would be killed here.
expect "$(timeout 30 "${page[@]}" --max-wait 60 --dump text)" "1-2-3 from script"

# Masks: password inputs and [data-private] always, and what --mask
# matches, come out as solid boxes: the same PNG, byte for byte, as a page
# that draws those boxes itself. A --mask that matches nothing writes none.
cat > "$WORK/data/mask.html" <<'HTML'
<!doctype html><body style="margin:0;background:#fff">
<input type="password" value="hunter2" style="position:absolute;left:0;top:0;width:100px;height:20px;box-sizing:border-box">
<div data-private style="position:absolute;left:0;top:40px;width:100px;height:20px;background:#0f0"></div>
<p class="secret" style="position:absolute;left:0;top:80px;margin:0;width:100px;height:20px;background:#00f"></p>
<p style="position:absolute;left:0;top:120px;margin:0;width:100px;height:20px;background:#00f"></p>
</body>
HTML
cat > "$WORK/data/masked.html" <<'HTML'
<!doctype html><body style="margin:0;background:#fff">
<div style="position:absolute;left:0;top:0;width:100px;height:20px;background:#123456"></div>
<div style="position:absolute;left:0;top:40px;width:100px;height:20px;background:#123456"></div>
<div style="position:absolute;left:0;top:80px;width:100px;height:20px;background:#123456"></div>
<p style="position:absolute;left:0;top:120px;margin:0;width:100px;height:20px;background:#00f"></p>
</body>
HTML
shoot=(wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" fetch --quiet)
"${shoot[@]}" file:///data/mask.html --screenshot /data/mask.png --mask .secret --mask-color '#123456'
"${shoot[@]}" file:///data/masked.html --screenshot /data/masked.png
expect "$(cmp "$WORK/data/mask.png" "$WORK/data/masked.png" && echo same)" "same"
rm -f "$WORK/data/unmatched.png"
expect_status 1 "${shoot[@]}" file:///data/mask.html --screenshot /data/unmatched.png --mask .absent
expect "$([ -e "$WORK/data/unmatched.png" ] || echo none)" "none"

# Frames are painted, at their iframe's size: a page with one is byte for
# byte a page that draws the same boxes itself. In a sandboxed data: frame,
# which the page can't read (a Grafana Page is one), a password input is
# still masked.
cat > "$WORK/data/frame.html" <<'HTML'
<!doctype html><body style="margin:0;background:#fff">
<iframe style="position:absolute;left:20px;top:30px;border:4px solid #00f;width:200px;height:100px" srcdoc="<body style='margin:0;background:#fc0'><div style='position:absolute;left:10px;top:10px;width:50px;height:20px;background:#0a0'></div></body>"></iframe>
<iframe sandbox="allow-scripts" style="position:absolute;left:20px;top:200px;border:0;width:200px;height:100px" src="data:text/html,<body style='margin:0;background:%23fc0'><input type=password value=hunter2 style='position:absolute;left:10px;top:10px;width:100px;height:20px;box-sizing:border-box'></body>"></iframe>
</body>
HTML
cat > "$WORK/data/unframed.html" <<'HTML'
<!doctype html><body style="margin:0;background:#fff">
<div style="position:absolute;left:20px;top:30px;border:4px solid #00f;width:200px;height:100px;background:#fc0"><div style="position:absolute;left:10px;top:10px;width:50px;height:20px;background:#0a0"></div></div>
<div style="position:absolute;left:20px;top:200px;width:200px;height:100px;background:#fc0"><div style="position:absolute;left:10px;top:10px;width:100px;height:20px;background:#111111"></div></div>
</body>
HTML
"${shoot[@]}" file:///data/frame.html --screenshot /data/frame.png
"${shoot[@]}" file:///data/unframed.html --screenshot /data/unframed.png
expect "$(cmp "$WORK/data/frame.png" "$WORK/data/unframed.png" && echo same)" "same"
expect "$("${shoot[@]}" file:///data/frame.html --eval 'document.querySelector("iframe").contentWindow.innerWidth + "x" + document.querySelector("iframe").contentWindow.innerHeight')" "200x100"

# What a Grafana Page needs of frames: messages carry a structured clone,
# so an ArrayBuffer is one in the receiving realm, and transferred
# MessagePorts, forwarded on by a frame that received them. The page sends
# a buffer and a port to a sandboxed data: frame, which forwards both to its
# own, which checks them and answers through the port.
cat > "$WORK/data/pages.html" <<'HTML'
<!doctype html><body><script>
const inner = "\x3cscript>addEventListener('message', (e) => { if (e.source !== parent || e.ports.length !== 1) return; e.ports[0].postMessage((e.data.bytes instanceof ArrayBuffer) + ' ' + new TextDecoder().decode(e.data.bytes)); });\x3c/script>";
const outer = "\x3cscript>const inner = document.createElement('iframe'); inner.sandbox = 'allow-scripts'; let pending, loaded = false;"
  + " const go = () => { if (pending && loaded) inner.contentWindow.postMessage(pending.data, '*', [pending.ports[0], pending.data.bytes]); };"
  + " addEventListener('message', (e) => { if (e.source === parent) { pending = e; go(); } });"
  + " inner.addEventListener('load', () => { loaded = true; go(); });"
  + " inner.src = 'data:text/html;charset=utf-8,' + encodeURIComponent(" + JSON.stringify(inner).replace(/</g, '\\x3c') + "); document.body.append(inner);\x3c/script>";
const frame = document.createElement('iframe');
frame.sandbox = 'allow-scripts';
frame.addEventListener('load', () => {
  const channel = new MessageChannel();
  channel.port1.onmessage = (e) => { document.title = 'answer: ' + e.data; };
  const bytes = new TextEncoder().encode('bundle').buffer;
  frame.contentWindow.postMessage({ bytes }, '*', [channel.port2, bytes]);
});
frame.src = 'data:text/html;charset=utf-8,' + encodeURIComponent(outer);
document.body.append(frame);
</script></body>
HTML
expect "$("${shoot[@]}" file:///data/pages.html --max-wait 10 --eval 'document.title')" "answer: true bundle"

# A burst of requests to one host waits its turn rather than opening a
# socket each: under a low descriptor limit (as eryx's proxy sets one),
# all 40 succeed.
cat > "$WORK/data/burst.html" <<'HTML'
<!doctype html><script>
Promise.allSettled(Array.from({ length: 40 }, (_, i) => fetch('https://example.com/?' + i, { mode: 'no-cors' })))
  .then((results) => { document.title = 'ok ' + results.filter((r) => r.status === 'fulfilled').length + '/40'; });
</script>
HTML
expect "$(ulimit -n 40; wasmtime run -S inherit-network -S allow-ip-name-lookup --dir "$WORK/data::/data" "$OUT/component.wasm" \
    fetch --quiet file:///data/burst.html --wait 8 --eval document.title)" "ok 40/40"

# Running out of memory is said on stderr, even when the page catches the
# error and carries on, as a page usually does.
cat > "$WORK/data/oom.html" <<'HTML'
<!doctype html><script>
try { const kept = []; for (;;) kept.push(new Array(1 << 20).fill(Math.random())); }
catch (error) { document.title = 'caught ' + error; }
</script>
HTML
expect "$(wasmtime run -W max-memory-size=268435456 --dir "$WORK/data::/data" "$OUT/component.wasm" \
    fetch --quiet file:///data/oom.html --eval document.title 2>&1)" "the JavaScript engine ran out of memory"

# A text dump leaves out what a browser running scripts never shows.
cat > "$WORK/data/noscript.html" <<'HTML'
<!doctype html><body><noscript><p>JavaScript is required</p></noscript><p>shown</p></body>
HTML
expect "[$(wasmtime run --dir "$WORK/data::/data" "$OUT/component.wasm" fetch --quiet file:///data/noscript.html --dump text)]" "[shown]"

# Over the network, with TLS: the certificates are built in.
expect "$(wasmtime run -S inherit-network -S allow-ip-name-lookup "$OUT/component.wasm" \
    fetch --quiet https://example.com --dump text)" "documentation examples"

# And with a CA bundle named by SSL_CERT_FILE, as eryx gives every command
# its proxy's: those roots are added to the built-in ones.
mkdir -p "$WORK/etc"
cp "$(readlink -f /etc/ssl/certs/ca-certificates.crt)" "$WORK/etc/ca-certificates.crt"
expect "$(wasmtime run -S inherit-network -S allow-ip-name-lookup --dir "$WORK/etc::/etc" \
    --env SSL_CERT_FILE=/etc/ca-certificates.crt "$OUT/component.wasm" \
    fetch --quiet https://example.com --dump text)" "documentation examples"

# WASI has no child processes for scrape's workers.
expect_status 1 wasmtime run "$OUT/component.wasm" scrape --quiet https://example.com
