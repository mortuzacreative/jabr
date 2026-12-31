# Changelog

## Unreleased

- `jabr build FILE --form` makes a web page with a form for each `pub` function: one file that opens with a double-click, shows the result as you type, and explains broken rules in plain words. See [Forms](https://mortuzacreative.github.io/jabr/forms.html).
- `jabr build FILE --js` makes a JavaScript package with the file's `pub` functions, for apps in JavaScript or TypeScript. Contracts, rules and argument types are checked on every call, and TypeScript types are included. See [Jabr in a JavaScript app](https://mortuzacreative.github.io/jabr/javascript.html).
- Generic functions: a lowercase letter in a parameter's type stands for any type, as in `fn first_or(xs: [a], fallback: a) -> a`, and `n` for any number. Compiled code gets a copy for each type, so they cost nothing. See [Functions for any type](https://mortuzacreative.github.io/jabr/functions.html#functions-for-any-type).
- Default values for parameters: `fn greet(name: str, greeting: str = "Hello") -> str`. A default is any expression, worked out at each call that leaves the argument out, and can use the parameters before it. See [Default values](https://mortuzacreative.github.io/jabr/functions.html#default-values).
- `break` and `continue`. Both, and `return`, can also follow `then`, `else` or `->` on the same line: `if x < 0 then continue`. The two words can no longer be used as names. See [break and continue](https://mortuzacreative.github.io/jabr/control-flow.html#break-and-continue).
- Compiled programs check the effects of lambdas and of functions passed as values, as the interpreter always did: a function without `uses io` can no longer be made to print by passing it a lambda that does. The same check now covers `x.f` and `xs | map f`.
- An error in a lambda called from another module names the file the lambda is in (interpreter).
- An error inside a `requires` lists the function it belongs to in compiled programs too, and a `requires` on `main` is checked in them.
- An unknown type name in a `let` inside a function or test is found before the program runs.

## 0.1.1

- `lsp`, and so the VS Code extension: go to definition and hover also work for the name after a dot (`shapes.area`, `user.name`), and go to definition for named arguments, patterns and imports.
- Compiled programs sort whole numbers about four times as fast, and `div` and `%` by a constant power of two are a single instruction.
- VS Code extension: running a file without an open folder no longer says "The terminal process failed to launch".

## 0.1.0

The first release. Jabr is a small language with short syntax and strict checks, made to be easy to write correctly for people and AI models alike. The [documentation](https://mortuzacreative.github.io/jabr/) covers all of it, and the [playground](https://mortuzacreative.github.io/jabr/playground/) runs it in your browser.

**The language**
- Static types with inference inside functions, records, sum types, and `match` that must cover every case.
- No null and no exceptions: `T?` for values that may be missing, `T ! E` for operations that may fail.
- Pipelines: `orders | where .paid | map .total | sum`.
- Effects in signatures: a function that prints, reads files or uses the network says so with `uses`.
- Contracts: `requires`, `ensures`, and types with rules such as `int where it > 0`. They're proven with Z3, tested with random inputs, or checked while running.

**The tools**, all in one `jabr.exe`
- `run` compiles to machine code and starts at once; `build` writes a standalone `.exe` or WebAssembly.
- `check`, `test`, `prove` and `fmt`, with `--json` output for editors and AI agents.
- `lsp`: errors as you type, quick fixes, completion, rename and more, in editors that support language servers.
- `new`, `add`, `deps` and `search`: packages from a registry or git, with a lock file. The first packages are `text`, `csv` and `dates`.

**Good to know**
- The download is for 64-bit Windows. The interpreter in the repository runs wherever Python 3.10 does.
- The language and the built-in functions may still change before 1.0. The [limits](https://mortuzacreative.github.io/jabr/limits.html) page lists what's missing.
