# pnpm's smoke test, sourced by clis/smoke.sh (see there).
#
# Its threads need the component model's threading builtins and WASI 0.3.
# The registry is reached directly here; inside eryx it's through the child
# proxy (`$HTTPS_PROXY`, `$SSL_CERT_FILE`), which eryx's own tests cover.
mkdir -p "$WORK/root/work" "$WORK/root/home" "$WORK/root/tmp"
pnpmw() {
    wasmtime run -W component-model-threading -S p3 -S inherit-network -S allow-ip-name-lookup \
        --dir "$WORK/root::/" --env HOME=/home --env PWD=/work "$OUT/component.wasm" "$@" 2>&1
}
expect "$(pnpmw --version)" "12.26.0"

# As a sandbox without symlinks or hard links needs it.
printf '{ "name": "smoke", "version": "0.0.0", "private": true }\n' > "$WORK/root/work/package.json"
printf 'nodeLinker: hoisted\npackageImportMethod: copy\n' > "$WORK/root/work/pnpm-workspace.yaml"

# `add` resolves, fetches both packages (is-odd depends on is-number), fills
# the store through the threaded writer, and writes the lockfile.
expect "$(pnpmw add is-odd@3.0.1)" "+ is-odd 3.0.1"
expect "$(cat "$WORK/root/work/package.json")" '"is-odd":"3.0.1"'
expect "$(cat "$WORK/root/work/pnpm-lock.yaml")" "is-number@6.0.0"
expect "$(cat "$WORK/root/work/node_modules/is-odd/package.json")" '"name": "is-odd"'
[ -f "$WORK/root/work/node_modules/is-number/index.js" ] || { echo "::error::pnpm: is-number wasn't hoisted"; exit 1; }

# A frozen install from that lockfile alone, with a cold store.
rm -rf "$WORK/root/work/node_modules" "$WORK/root/home"
mkdir "$WORK/root/home"
expect "$(pnpmw install --frozen-lockfile --ignore-scripts)" "Lockfile is up to date"
[ -f "$WORK/root/work/node_modules/is-odd/index.js" ] || { echo "::error::pnpm: the frozen install left no is-odd"; exit 1; }
links="$(find "$WORK/root/work/node_modules" -type l -o -type f -links +1 | head -1)"
[ -z "$links" ] || { echo "::error::pnpm: hoisted + copy left a link: $links"; exit 1; }

# A lockfile that doesn't match package.json fails a frozen install.
printf '{ "name": "smoke", "version": "0.0.0", "private": true, "dependencies": { "is-even": "1.0.0" } }\n' \
    > "$WORK/root/work/package.json"
expect_status 1 wasmtime run -W component-model-threading -S p3 --dir "$WORK/root::/" --env HOME=/home \
    --env PWD=/work "$OUT/component.wasm" install --frozen-lockfile --ignore-scripts
