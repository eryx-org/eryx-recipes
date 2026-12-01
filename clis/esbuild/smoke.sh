# esbuild's smoke test, sourced by clis/smoke.sh (see there).
mkdir -p "$WORK/proj/src"
cat > "$WORK/proj/src/greet.ts" << 'TS'
export function greet(name: string): string {
    return `hello, ${name}`;
}
TS
cat > "$WORK/proj/src/app.ts" << 'TS'
import { greet } from "./greet";
interface Fruit { name: string }
const fruit: Fruit = { name: "banana" };
console.log(greet(fruit.name));
TS
printf 'let x: number = 1 + 2;\nexport type T = string;\n' > "$WORK/proj/src/typed.ts"
printf 'const a = 1 + 2; console.log(a)\n' > "$WORK/proj/src/fold.js"
printf 'import { nope } from "./missing";\nconsole.log(nope);\n' > "$WORK/proj/src/broken.ts"
# A package in node_modules, found through its package.json, and a
# tsconfig.json path alias: the resolver reads every directory from / down.
mkdir -p "$WORK/proj/node_modules/fruitlib/lib" "$WORK/proj/src/lib"
printf '{"name":"fruitlib","version":"1.0.0","main":"lib/index.js"}\n' \
    > "$WORK/proj/node_modules/fruitlib/package.json"
printf 'exports.ripen = (s) => s + " (ripe)";\n' > "$WORK/proj/node_modules/fruitlib/lib/index.js"
printf '{"compilerOptions":{"baseUrl":".","paths":{"@lib/*":["src/lib/*"]}}}\n' \
    > "$WORK/proj/tsconfig.json"
printf 'export const basket: string[] = ["cherry"];\n' > "$WORK/proj/src/lib/basket.ts"
cat > "$WORK/proj/src/pkg.ts" << 'TS'
import { ripen } from "fruitlib";
import { basket } from "@lib/basket";
console.log(basket.map(ripen).join());
TS

ebw() {
    timeout 120 wasmtime run -S p3 -W component-model-async -W component-model-more-async-builtins \
        -W max-wasm-stack=8388608 --dir "$WORK/proj::/proj" --env PWD=/proj \
        "$OUT/component.wasm" "$@"
}

expect "$(ebw --version 2>&1)" "0.28.2"
# A transform from a file to stdout: the types are stripped.
out="$(ebw /proj/src/typed.ts 2>&1)"
expect "$out" "let x = 1 + 2;"
if grep -q 'number\|type T' <<< "$out"; then
    echo "::error::$NAME: the types weren't stripped"; exit 1
fi
# The same transform from stdin, and a bundle with stdin as its entry point.
out="$(ebw --loader=ts < "$WORK/proj/src/typed.ts" 2>&1)"
expect "$out" "let x = 1 + 2;"
# Its imports resolve against the working directory, /proj.
out="$(printf 'import { greet } from "./src/greet";\nconsole.log(greet("kiwi"));\n' |
    ebw --bundle --loader=ts 2>&1)"
expect "$out" 'hello, ${name}'
expect "$out" 'greet("kiwi")'
# Minifying folds the constant.
expect "$(ebw /proj/src/fold.js --minify 2>&1)" "console.log(3)"
# A bundle from files to a file: resolves the import, strips the types and
# writes the output where it's told to.
expect "$(ebw /proj/src/app.ts --bundle --format=esm --outfile=/proj/out/app.js 2>&1)" "app.js"
expect "$(cat "$WORK/proj/out/app.js")" 'hello, ${name}'
expect "$(cat "$WORK/proj/out/app.js")" 'greet(fruit.name)'
if grep -q 'interface\|: string' "$WORK/proj/out/app.js"; then
    echo "::error::$NAME: the bundle still has types"; exit 1
fi
# Relative paths, against the working directory.
expect "$(ebw src/app.ts --bundle --minify --outdir=dist 2>&1)" "dist/app.js"
expect "$(cat "$WORK/proj/dist/app.js")" "hello, "
expect "$(ebw src/pkg.ts --bundle --platform=node --outfile=out/pkg.js 2>&1)" "out/pkg.js"
expect "$(cat "$WORK/proj/out/pkg.js")" '(ripe)'
expect "$(cat "$WORK/proj/out/pkg.js")" '"cherry"'
# An unresolvable import is a build error, exit status 1.
expect_status 1 ebw /proj/src/broken.ts --bundle --outfile=/proj/out/broken.js
expect "$(ebw /proj/src/broken.ts --bundle 2>&1 || true)" 'Could not resolve "./missing"'
