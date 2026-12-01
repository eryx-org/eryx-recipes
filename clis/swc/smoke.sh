# swc's smoke test, sourced by clis/smoke.sh (see there).
# Its stdout only: `swc compile` prints each input's name on stderr.
swcw() { wasmtime run --env PWD=/data --dir "$WORK/data::/data" "$OUT/component.wasm" "$@"; }
TS='{"jsc":{"parser":{"syntax":"typescript"},"target":"es2022"}}'

# TypeScript on stdin: the types are stripped.
out="$(printf 'interface P { name: string }\nexport const greet = (p: P): string => `hi ${p.name}`;\n' |
    swcw compile --config-json "$TS" --filename in.ts)"
expect "$out" 'export const greet = (p)=>`hi ${p.name}`;'
if grep -qE 'interface|: string' <<< "$out"; then echo "::error::swc: types weren't stripped"; exit 1; fi

# Downlevelling to ES5 (swc's default target), and minifying, from
# --config-json.
out="$(printf 'const add = (a, b) => a + b;\nconsole.log(add(1, 2));\n' |
    swcw compile --filename in.js)"
expect "$out" "var add = function add(a, b) {"
out="$(printf 'function long_name(first_argument) { return first_argument * 2; }\nconsole.log(long_name(21));\n' |
    swcw compile --config-json '{"minify":true,"jsc":{"minify":{"compress":true,"mangle":true}}}' --filename in.js)"
expect "$out" "console.log(42)"
if grep -q first_argument <<< "$out"; then echo "::error::swc: output wasn't minified"; exit 1; fi

# A file, with the .swcrc in the working directory: TSX, JSX compiled to
# React.createElement calls.
mkdir -p "$WORK/data/src/lib"
cat > "$WORK/data/.swcrc" <<'EOF'
{
  "jsc": {
    "parser": { "syntax": "typescript", "tsx": true },
    "transform": { "react": { "runtime": "classic" } },
    "target": "es2020"
  },
  "module": { "type": "commonjs" }
}
EOF
cat > "$WORK/data/src/app.tsx" <<'EOF'
import { label } from "./lib/label";
type Props = { who: string };
export const App = ({ who }: Props) => <h1 className="hi">{label(who)}</h1>;
EOF
cat > "$WORK/data/src/lib/label.ts" <<'EOF'
export function label(who: string): string { return `hello ${who}`; }
EOF
out="$(swcw compile src/app.tsx)"
expect "$out" 'React.createElement("h1", {'
expect "$out" 'require("./lib/label")'
if grep -q Props <<< "$out"; then echo "::error::swc: types weren't stripped"; exit 1; fi

# A directory, to --out-dir: every file, with the tree kept.
swcw compile src --out-dir out > /dev/null 2>&1 || { swcw compile src --out-dir out; exit 1; }
expect "$(cat "$WORK/data/out/src/app.js")" 'React.createElement("h1"'
expect "$(cat "$WORK/data/out/src/lib/label.js")" 'function label(who) {'

# A syntax error fails, naming where.
printf 'const x = ;\n' > "$WORK/data/src/broken.ts"
expect_status 1 wasmtime run --env PWD=/data --dir "$WORK/data::/data" "$OUT/component.wasm" compile src/broken.ts
expect "$(swcw compile src/broken.ts 2>&1 || true)" "Expression expected"
