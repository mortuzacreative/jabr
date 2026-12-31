# Limits

What Jabr 0.1 doesn't do yet, and where the versions differ.

## Not in the language yet

| Missing | Instead |
|---|---|
| `break` and `continue` | The loop's condition, or `return` from a function |
| Records and sum types with type letters (`Pair(a, b)`) | A tuple, or a type for each use; [functions can have them](functions.md#functions-for-any-type) |
| Functions inside functions | A lambda, or another function in the file |
| Default values for parameters | A second function |
| `bytes` | Reserved, with no functions yet |
| Threads and async | |
| Databases | The effect `db` is reserved |
| Modules such as `std.http` | The [built-in functions](stdlib.md), which need no `use` |

## Platforms

The native toolchain and its executables are for 64-bit Windows. The interpreter runs wherever Python 3.10 does, and WebAssembly runs in browsers and Node.js.

## Differences between the versions

The interpreter, native code and WebAssembly give the same output and errors, and automatic tests compare them. These are the known exceptions:

| | Interpreter | Native and WebAssembly |
|---|---|---|
| Nested calls before a stack overflow error | 3,000 | 100,000 |
| An `int` in a list of floats prints as | `2` | `2.0` |
| Parameters of type `any` | work | not supported |
| `len` of a tuple | works | not supported |
| Changing part of an item in place (`p.tags[0] = x`) | works | not supported |
| A built-in function passed as a value to your own function | works | not supported; use a lambda such as `(a, b) -> max(a, b)` |
| A generic function that calls itself with an ever larger type (`f([x])` in `f(x: a)`) | works | not supported |
| A function that might use a top-level variable before it's set | an error if it happens | refused; move the variable up |

"Not supported" always means a clear error ([E0801](error-codes.md#e0801-not-supported-when-compiling)) when compiling. WebAssembly also has no files, JSON, HTTP, keyboard input, arguments or environment variables.

## Contracts

The prover handles whole numbers, booleans and records of them. Contracts about text, lists, floats and loops are tested and checked while running instead.

## Stability

Until version 1.0, details of the language and the built-in functions may change between releases. Error codes keep their meaning.

Found a bug, or something missing here? [Open an issue](https://github.com/mortuzacreative/jabr/issues).
