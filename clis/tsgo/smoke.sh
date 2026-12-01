# tsgo's smoke test, sourced by clis/smoke.sh (see there).
# A small project under /proj: one that type-checks, and one with an error.
mkdir -p "$WORK/proj/src" "$WORK/bad"
cat > "$WORK/proj/tsconfig.json" << 'JSON'
{
  "compilerOptions": {
    "target": "es2022",
    "module": "nodenext",
    "strict": true,
    "rootDir": "src",
    "outDir": "out",
    "declaration": true
  },
  "include": ["src"]
}
JSON
cat > "$WORK/proj/src/fruit.ts" << 'TS'
export interface Fruit { name: string; count: number }
export const total = (fs: readonly Fruit[]): number => fs.reduce((n, f) => n + f.count, 0);
TS
cat > "$WORK/proj/src/main.ts" << 'TS'
import { total, type Fruit } from "./fruit.js";
const fruit: Fruit[] = ["banana", "apple", "cherry"].map((name) => ({ name, count: name.length }));
// Array.prototype.at is in the bundled lib.es2022.array.d.ts.
console.log(total(fruit), fruit.at(-1)?.name.toUpperCase());
TS
cp "$WORK/proj/tsconfig.json" "$WORK/bad/tsconfig.json"
mkdir -p "$WORK/bad/src"
printf 'const n: number = "not a number";\nexport {};\n' > "$WORK/bad/src/bad.ts"

tsgow() {
    timeout 300 wasmtime run -S p3 -W component-model-async -W component-model-more-async-builtins \
        -W max-wasm-stack=8388608 \
        --dir "$WORK/proj::/proj" --dir "$WORK/bad::/bad" \
        --env TERM=dumb "$OUT/component.wasm" "$@" 2>&1
}
expect "$(tsgow --version)" "Version 7.0.2"
# Type-check only: no errors, no output.
tsgow --noEmit -p /proj
[ ! -e "$WORK/proj/out" ] || { echo "::error::$NAME: --noEmit wrote $WORK/proj/out"; exit 1; }
# A type error is reported with its code, and the exit status says so.
out="$(tsgow --noEmit -p /bad)" && { printf '%s\n' "$out"; echo "::error::$NAME: expected a type error"; exit 1; }
expect "$out" "error TS2322: Type 'string' is not assignable to type 'number'."
# tsc's exit statuses come through: 1 when errors skip the output, 2 when
# it's written anyway.
expect_status 1 tsgow --noEmit -p /bad
expect_status 2 tsgow -p /bad
[ -f "$WORK/bad/out/bad.js" ] || { echo "::error::$NAME: no $WORK/bad/out/bad.js"; exit 1; }
# Emitting the project writes its .js (CommonJS, as there's no package.json
# saying otherwise, at es2022, so ?. stays) and .d.ts.
tsgow -p /proj
expect "$(cat "$WORK/proj/out/main.js")" 'require("./fruit.js")'
expect "$(cat "$WORK/proj/out/main.js")" 'fruit.at(-1)?.name.toUpperCase()'
expect "$(cat "$WORK/proj/out/fruit.d.ts")" 'export declare const total'
