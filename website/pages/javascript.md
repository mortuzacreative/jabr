# Jabr in a JavaScript app

Write the calculations that must be right in Jabr, and call them from JavaScript or TypeScript, in a browser or on a server.

`jabr build FILE --js` makes a JavaScript package with the file's `pub` functions. The rest of the app stays as it is.

## Start here

Put the rules in a file, with `pub` before each function the app will call:

```jabr
type Percent = int where it >= 0 and it <= 100

# The commission on a sale, in whole cents.
pub fn commission(sales: int, rate: Percent = 5) -> int
  requires sales >= 0
  ensures result <= sales
  div(sales * rate, 100)
```

Build the package:

```powershell
jabr build rules.jabr --js
```

This makes the folder `rules-js`. Import it like any other module:

```js
import { commission } from "./rules-js/index.js";

commission(50000);      // 2500
commission(50000, 10);  // 5000
```

The folder has everything it needs, and nothing has to be installed. Build it again after each change to the Jabr file.

## When a rule is broken

Contracts and types with rules are checked on every call. A broken one throws a `JabrError`:

```js
import { commission, JabrError } from "./rules-js/index.js";

try {
  commission(-1);
} catch (e) {
  if (!(e instanceof JabrError)) throw e;
  e.code;     // "E0301"
  e.message;  // "requires failed for fn commission: sales >= 0"
  e.values;   // "sales = -1, rate = 5"
  e.fix;      // "the caller must pass values where `sales >= 0` is true"
  e.report;   // all of it, with the line in the Jabr file
}
```

So does anything else that stops a Jabr program, like dividing by zero, and an argument of the wrong type: `commission("1")` is an [E0401](error-codes.md#e0401-wrong-type). After an error, the functions can be called as before.

An error a function *returns* isn't thrown. It's an ordinary value, as in Jabr: see `T ! E` below.

## Values

| Jabr | JavaScript |
|---|---|
| `int`, `float` | a number |
| `bool`, `str` | a boolean, a string |
| `T?` | the value, or `null` |
| `[T]` and `(A, B)` | an array |
| `{K: V}` | a `Map`; as an argument, a plain object also works if the keys are `str` |
| a record | an object: `{name: "pen", price: 200}` |
| a sum type | an object with its `type`: `{type: "Circle", r: 2}` |
| a sum type where no case has fields | a string: `"Red"` |
| `T ! E` | `{ok: true, value}` or `{ok: false, error}` |

- An argument that has a [default value](functions.md#default-values) can be left out, or be `undefined`.
- An `int` can have 64 bits, but a JavaScript number is only exact up to 9,007,199,254,740,991. A larger result is an error, never a rounded number. A larger argument can be a `BigInt`.
- A misspelled field name is an error.
- Arguments and results are copies: a Jabr function never changes your objects.

## TypeScript

The package has the types of all functions, records and sum types, made from the Jabr file. Editors show each function's signature and contracts, and the comment above it.

```ts
export function commission(sales: number, rate?: Percent): number;
```

## What's in the package

| File | Contents |
|---|---|
| `index.js` | The functions, compiled to [WebAssembly](building.md#webassembly) |
| `index.d.ts` | Their TypeScript types |
| `host.mjs` | What the compiled code needs: text, maps, memory |
| `package.json` | The name and version, for npm. Written only the first time, so your changes stay |

It's an ES module: use `import`, not a `<script>` without `type="module"`. A small package is about 50 KB, and a simple call takes less than a microsecond.

## Limits

- `pub` functions that JavaScript can't call are left out, and `jabr build` says why: those that take or return a function, are [generic](functions.md#functions-for-any-type), or use files or the network. For a generic function, add a `pub` one for the types you need that calls it.
- As when another Jabr file imports it, only the file's top-level `let`s and `var`s run. `main` and other statements don't.
- JSON functions, `args`, `env` and `read_line` [aren't supported](building.md#webassembly), also inside the functions you call.
- `print` writes to the console.
- Deep recursion stops at the JavaScript engine's limit, which is lower than Jabr's own: several thousand nested calls.
