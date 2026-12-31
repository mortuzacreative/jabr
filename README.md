# Jabr

A compact, AI-first programming language: Python-like brevity, strong types, contracts, and effects in every function signature. See [SPEC.md](SPEC.md) for the language design.

**New here? Start with [GUIDE.md](GUIDE.md)**, a twenty-minute tour where every example runs. The full documentation is at **https://mortuzacreative.github.io/jabr/**.

This folder holds two implementations that behave the same, checked against each other on every test program:
- **`jabr/`**: the reference interpreter, in Python. It's slow, but it fixes the language's behaviour precisely.
- **`jabrc/`**: the native toolchain, in Rust. It compiles to machine code and adds `jabr build`, `fmt`, `lsp`, `new` and `deps`.

## Install

**Windows:** download [jabr-0.1.1-windows-x64.zip](https://github.com/mortuzacreative/jabr/releases/download/v0.1.1/jabr-0.1.1-windows-x64.zip), unpack it, and run `.\jabr run examples\hello.jabr` in its folder. The [install page](https://mortuzacreative.github.io/jabr/install.html) has the details. Nothing to install: try the [playground](https://mortuzacreative.github.io/jabr/playground/).

## Quick start with the interpreter

Needs Python 3.10 or later. Contract proofs also need `z3-solver` (optional).

```powershell
.\jabr.cmd run examples\hello.jabr
```

```powershell
.\jabr.cmd test examples\bank.jabr
```

```powershell
.\jabr.cmd check examples\orders.jabr --json
```

Without the launcher: `python -m jabr run FILE` from this folder.

| Command | What it does |
|---|---|
| `jabr run FILE [ARGS...] [-- ARGS...]` | Runs top-level code, then `main()` if it exists; `args()` gives ARGS (everything after `--` goes to the program unchanged, even `--json`) |
| `jabr test FILE` | Runs the file's `test` blocks, then tests contracts with random inputs |
| `jabr check FILE` | Type-checks and proves contracts, without running |
| `jabr prove FILE` | Lists every contract as proven, failing, or left to runtime |
| `jabr fmt FILE... [--check]` | Rewrites files in the one canonical layout (native toolchain) |
| `jabr new NAME` | Starts a package: `jabr.toml`, `main.jabr`, `.gitignore` (native) |
| `jabr deps [--update]` | Fetches the git dependencies in `jabr.toml`, pinned in `jabr.lock` (native) |
| `jabr lsp` | A language server for editors: errors as you type, quick fixes, rename, find references, hover, go to definition, completion, formatting, outline (native; see `editors/README.md`) |
| `--json` | Errors and test results as JSON, for editors and AI agents |

## Native toolchain (no Python needed)

`jabrc/` is the native Jabr toolchain, written in Rust. It does two things:

- **`jabr check`**: the full lexer, parser, type checker, effect checks and module loading, with no third-party libraries. It gives **exactly the same errors** as the Python version on every example, benchmark and test program (96 programs, 41 with errors; see `python tests/compare_native.py`). It's about 10× faster than the Python checker.
- **`jabr run`**: compiles the program to machine code with [Cranelift](https://cranelift.dev) and runs it. Recursive fib(32) takes about 32 ms, in the same range as Node.js, and about 1,600× faster than the Python interpreter. A prime sieve up to 10 million takes about 85 ms. Every safety check stays on: 64-bit overflow, division by zero, `requires` / `ensures`, refinement types and stack overflow.

```powershell
cd jabrc
cargo build --release
.\target\release\jabr.exe run ..\examples\fib.jabr
```

**Standalone executables:** `jabr build app.jabr` writes `app.exe`, a single file that runs on any Windows machine with nothing installed (no Python, no Jabr). The program is compiled ahead of time: Cranelift writes its machine code to an object file, which is linked with the runtime library (`jabrc/rt`, built as `libjabr_rt.a`). The result is about 1 MB and starts in about 17 ms, including process start. Its speed matches `jabr run` (fib 31 ms, sieve 82 ms). Every error shows up at build time. The `.exe` doesn't contain the program's source, except the lines quoted in its runtime error messages. Building needs the Rust GNU toolchain on the build machine, for its linker; the `.exe` doesn't. `jabr build --embed` makes the older kind instead: the 10 MB toolchain with the source inside, compiled when it starts, which needs no linker.

```powershell
.\target\release\jabr.exe build ..\examples\shapes.jabr -o shapes.exe
.\shapes.exe
```

Native code covers `int`, `float`, `bool`, `str`, lists (`[T]`, nested too), tuples, records and sum types (recursive ones too), optionals (`T?`), results (`T ! E`, with `?`) and maps (insertion-ordered, any key type): `match` with nested patterns, `with`, functions and recursion, `let` / `var`, `if`, `while`, `for` over ranges, lists and strings, string interpolation, string and list builtins, and contracts. Pipelines such as `xs | where (x -> x > 0) | map .name` compile to plain loops with the lambda inlined. Lists keep value semantics: changing an item copies the list first if another name can see it. Lists of bools take one byte per item, and `range(...)` at the start of a pipeline is looped over without building a list. A loop that uses a list only as `xs[i]` and creates no objects checks the copy-on-write flag once and reads the length once, before the loop; the bounds check on each access stays. Every example and benchmark program runs natively. Modules work natively too: `use lib` and `use lib (names)`, with `lib.name(...)`, types and refinement types from other files, and nested imports. They're all compiled into one program, so a built `.exe` doesn't need the module files. Function values are native as well: lambdas in variables (`let f = x -> x * 2`), functions as arguments and results (`fn adder(n: int) -> (int -> int) = x -> x + n`), named functions as values, and functions in lists and record fields. A lambda copies the values it uses into a closure, and shares a `var` that changes later (below). Anything native code can't compile yet gets a clear "not supported natively yet" error (E0801); those programs still run with `python -m jabr run`. `python tests/compare_native_run.py` checks that native code and the interpreter give the same output and the same errors.

Building on Windows uses the Rust GNU toolchain (`stable-x86_64-pc-windows-gnu`). Cranelift is pinned to 0.125 because newer releases need `dlltool`, which that toolchain doesn't ship in usable form.

Memory is reclaimed by a conservative mark-and-sweep garbage collector (`jabrc/src/gc.rs`). It runs only at safe points compiled into the program (function calls, and loops that create objects), scans the program's stack and registers for pointers, and frees what nothing points to. On `bench/churn.jabr`, which creates about 11 million short-lived objects, peak memory drops from 1,109 MB to 222 MB. `python tests/compare_native_run.py --gc-stress` collects at every safe point to check nothing in use is ever freed, and `--build` runs every program as a built executable.

`jabr test FILE` runs a file's `test` blocks natively, each in its own process, so a runtime error fails only that test; the output matches the interpreter's. `jabr fmt` rewrites files in the canonical layout (see below).

Native runtime errors list the calls that led to them (`in fn pct`, `in fn ratio`, `in fn main`), and contract errors show the values involved, exactly as the interpreter does.

A lambda can use and change the `var`s around it, natively and in WebAssembly too. When a variable can't change after the lambda is made (every assignment comes before it, outside any loop around it, and the lambda doesn't assign it), a copy behaves exactly like the variable, so the closure holds a copy. Otherwise the variable moves to a small cell on the heap that the function and the lambda share: `var n = 0` and a lambda that does `n += 1` make a counter. Code that uses the variable still works on a copy in a register, stored when it's assigned and read again only after calls that may change it. Lambdas compiled in place (`xs | map (x -> x + n)`) need neither.

`none` is a value like any other: `[none, none]`, `(1, none)`, `let a = none` and lambdas that give `none` all compile. A `none` that's kept is stored as an optional that is always empty.

One limit is on purpose: a function that uses a top-level variable can't be compiled (E0801) if the function might run before the variable is set. The interpreter stops with "unknown name" when that really happens. Moving the variable above the first call fixes both. Reading a field never counts as a call, even if a function has the same name.

`jabr prove FILE` runs natively too. It writes each proof obligation as SMT-LIB text and solves it with the Z3 library, which it loads when it runs: from `JABR_Z3`, from the Python `z3-solver` package, or from `PATH`. It gives the same report and counterexamples as the interpreter's prover (`tests/test_prove_native.py`). Unlike the interpreter, native `jabr check` and `jabr run` don't run the prover first, so they need no Z3.

Native `jabr test` also runs the contract tests with random inputs (below). It makes exactly the same inputs as the interpreter, because it reproduces Python's random number generator. So it finds the same failures and shrinks them to the same counterexamples, and each call runs in its own thread with a time limit.

Functions can read and change top-level variables, natively and in WebAssembly too. Each function works on a copy in a register, written back when it's assigned and read again after a call that may change it, so a program that doesn't use them pays nothing.

**Fuzzing:** `python tests/fuzz.py` writes random valid programs, runs each one with the interpreter, as native code and as WebAssembly, and reports any program where the output, the error or the exit code isn't the same in all three. It makes a failing program smaller before showing it. `--seed` and `--n` pick the programs, and `--gc-stress` collects garbage at every safe point. The differences it found are fixed and kept as tests (`tests/native/fuzz_found.jabr`, `optional_items.jabr`, `after_block.jabr`). It allows one known difference: an int among floats prints as `2` in the interpreter and `2.0` elsewhere.

**WebAssembly:** `jabr build app.jabr --wasm` writes `app.wasm`, a dependency-free WebAssembly module; `node jabrc/wasm/run.mjs app.wasm` runs it. It covers the whole language except files, JSON, HTTP, `read_line`, `args` and `env`: maps, function values and closures, modules and packages, and everything in the paragraphs above. Every check is kept, with the same error messages, `values:` lines and `in fn` traces as native code. Memory is reclaimed by a mark-and-sweep collector in the host code (`jabrc/wasm/host.mjs`), which finds what's in use from a shadow stack the program keeps. In Node, the recursive fib and the sieve run as fast as native code (39 and 91 ms); in a browser, a function that is one long loop runs a few times slower, because the engine's quick first compiler runs it to the end. `python tests/compare_wasm.py` checks every program it can build against native code (93 now, all identical), and `--gc-stress` does it with a collection at every safe point.

**Forms:** `jabr build rules.jabr --form` writes `rules.html`, one file with a form for each `pub` function: a box for each parameter, the result as you type, and broken rules explained in plain words. The page is `jabrc/src/form.html`, and `node tests/test_form.mjs` uses the forms as a person would.

**JavaScript packages:** `jabr build rules.jabr --js` writes `rules-js`, a folder a JavaScript or TypeScript app can import to call the file's `pub` functions: `import { commission } from "./rules-js/index.js"`. It has their types, and every contract is checked on every call. `node tests/test_js.mjs` checks it.

**Playground:** `playground/` is a web page where you type Jabr and get errors as you type, formatting, and a Run button. The whole front end (lexer, parser, type checker, formatter and the WebAssembly backend) is compiled to WebAssembly too (`jabrc/web`), so programs are checked, compiled and run in the browser, and nothing is sent anywhere. Build it with `python playground/build.py` (it needs `rustup target add wasm32-unknown-unknown`), then serve the folder: `python -m http.server -d playground`. `node tests/test_web.mjs` checks that the browser front end gives the same errors as `jabr check`.

## Standard library

Besides list, string and math builtins, programs can use files, the command line, JSON and HTTP, in both the interpreter and native code. A function that uses them must say so with `uses`.

| Functions | Effect |
|---|---|
| `read_file(path)`, `write_file(path, text)`, `append_file(path, text)` → `T ! IoErr`; `file_exists(path)`; `list_dir(path)` → `[str] ! IoErr` (sorted) | `fs` |
| `args()` → `[str]` (the program's arguments), `env(name)` → `str?`, `print`, `read_line()`, `now()`, `random()` | `io` |
| `http_get(url)`, `http_post(url, body)` → `str ! HttpErr` (`HttpFailed(msg)`, or `HttpStatus(code, body)` for 4xx/5xx; https works) | `net` |
| `parse_json(text)` → `Json ! JsonErr`, `to_json(j)` → `str`, `json_get(j, key)` → `Json` (`JNull` if missing) | none |
| `to_map(pairs)` → `{k: v}`, the inverse of `items(m)` | none |

JSON values have the type `Json = JNull | JBool(value) | JNum(value) | JStr(value) | JList(items) | JObj(fields)`, so they're handled with `match`. Numbers are floats, objects keep their key order, and `to_json` writes compact text. A parse error is `BadJson(msg, pos)`, with `pos` counting characters. The JSON parser is written by hand in both implementations so that they give the same results and errors. Native HTTP uses Windows' WinHTTP; when a request fails, the `HttpFailed` message can be worded differently from the interpreter's. Two complete programs are built on these:
- `examples/todo.jabr`: a to-do list kept in a JSON file (`jabr run examples/todo.jabr add "buy milk"`).
- `examples/logstat.jabr`: a summary of a log file, by level, by component and by most frequent error (`jabr run examples/logstat.jabr`, or `-- examples/app.log --json` for JSON).

Both use list patterns to read their arguments.

## Packages

A package is a folder with a `jabr.toml`:

```toml
[package]
name = "app"
version = "0.1.0"

[dependencies]
textkit = "^1.2"                                                     # from the registry
colors = { git = "https://github.com/someone/colors", version = "~0.3" }
pinned = { git = "https://github.com/someone/pinned", rev = "v1.2" }
shared = { path = "../shared" }
```

- **Versions:** a package's releases are its git tags (`v1.4.2` or `1.4.2`). A version range picks the newest release that matches: `^1.2` (or just `1.2`) means 1.2.0 up to, but not including, 2.0.0 (for 0.x versions, up to the next minor), `~1.2` means 1.2.x, `=1.2.3` exactly that, `>=1.0, <1.5` both, and `*` any. A `rev` pins a tag, branch or commit instead.
- **Packages so far:** `text` (padding, wrapping, tables), `csv` (reading and writing, records by column) and `dates` (parsing, arithmetic, weekdays), in `packages/`. Each has tests and contracts.
- **Several packages in one repository:** `dir = "packages/text"` says where one is, and its release tags start with the folder's name (`text-v1.2.0`).
- **Registry:** a dependency written as just a version range comes from the registry, `registry/index.toml` in this repository, which maps names to git URLs. `jabr add NAME` adds the newest release to `jabr.toml` (as `^X.Y.Z`) and installs it, and `jabr search WORD` lists packages. A project can use another registry (a git repository or a folder with an `index.toml`) with `[registry] index = "..."` or the `JABR_REGISTRY` environment variable.
- **Fetching:** `jabr deps` fetches git and registry dependencies into `.jabr/deps/` using the `git` you have, and writes the exact commits (and releases) to `jabr.lock`. Later runs reuse the locked commits until `jabr deps --update`, or until the range in `jabr.toml` no longer fits the locked release.
- **Imports:** `use textkit` loads the package's `lib.jabr`, and `use textkit.words` loads its `words.jabr`. This works the same way in the interpreter and the native toolchain.
- **Nesting:** a dependency's own dependencies are installed inside its folder, so two packages never clash.
- **Built executables** include every package.
- **Tests:** `tests/test_packages.py` covers this end to end with real git repositories.

## Formatting

`jabr fmt FILE...` rewrites files in one canonical layout, and `jabr fmt --check FILE...` only lists the files that would change (exit 1 if any). It keeps the program's line structure, every literal and every comment:
- **Indentation:** 2 spaces per block, plus 2 per open bracket on continuation lines and for lines that continue a pipeline with `|`.
- **Spacing:** one space around operators and after `,` and `:`. No space inside brackets, around `.`, or after a unary `-`.
- **Blank lines:** at most one in a row, plus one around every multi-line top-level item.

A space between a name and `(` is kept as written, because it matters: `map (x -> x * 2)` passes a lambda to a pipeline step, while `f(x)` is a call. After formatting, the result is parsed again and compared with the original; if the meaning would change, the file is left as it is.

## A taste

```
type Pos = int where it > 0
type Account = {owner: str, balance: int}

fn withdraw(acct: Account, amt: Pos) -> Account
  requires amt <= acct.balance
  ensures result.balance == acct.balance - amt
  = acct with balance: acct.balance - amt

test "withdraw lowers the balance"
  withdraw(Account("x", 10), 4).balance == 6
```

Breaking a contract gives an error with the values involved and a suggested fix:

```
bank.jabr:19:9: error[E0301]: requires failed for fn withdraw: amt <= acct.balance
  19 | withdraw(after, 500)
     |         ^
  values: acct = Account(owner: "ada", balance: 120), amt = 500
  fix: the caller must pass values where `amt <= acct.balance` is true
```

## What the interpreter checks

| Check | When |
|---|---|
| Types everywhere: arguments, returns, fields, operators, lambdas | **Before running** (type inference), and again at runtime |
| Unknown names, fields and types, with "did you mean" | Before running |
| `match` covers every case (variants, `Ok`/`Err`, `true`/`false`) | Before running |
| Using a value that might be `none` | Before running |
| Effects (`uses io` etc.) | Before running (direct calls), and at runtime (calls through lambdas) |
| `requires` / `ensures` / refinement types (`where`) | **Proven before running** with Z3 where possible; the rest at runtime |
| Integer overflow, division by zero | At runtime |

`jabr run` and `jabr test` refuse to start if the checker finds errors, so none of the program runs. See the roadmap in [SPEC.md](SPEC.md).

## Contract proofs

With Z3 installed (`python -m pip install z3-solver`), Jabr proves contracts for **every possible input** before running:

```powershell
.\jabr.cmd prove examples\bank.jabr
```

```
PROVEN   examples/bank.jabr:6  fn deposit: ensures result.balance == acct.balance + amt
PROVEN   examples/bank.jabr:15  call to withdraw: requires amt <= acct.balance
...
10 proven, 0 failing, 0 left to runtime checks
```

A contract that can be broken is an error, with a counterexample:

```
contracts.jabr:16:55: error[E0301]: requires failed for fn withdraw: amt <= acct.balance
  16 | fn pay(acct: Account, bill: Pos) -> Account = withdraw(acct, bill)
  values: acct = Account(owner: ?, balance: 0), amt = 1
  fix: the caller must make sure `amt <= acct.balance` holds, e.g. check it with an `if` first
```

A proven `ensures` is no longer checked at runtime. Contracts the prover can't decide (strings, lists, floats, loops) stay as runtime checks. Without Z3, everything is checked at runtime as before.

## Contract tests with random inputs

`jabr test` also tests every contract the prover couldn't settle. It calls each pure function (one with no `uses`) that has an `ensures` or a refinement-typed result with 100 random inputs. The inputs are built from the parameter types: records, sum types, lists, maps, optionals and refinement types too. Inputs that break `requires` are skipped. The test fails if an `ensures` is false, if the result doesn't fit the return type, or if the call fails another way, such as integer overflow. The failing input is shrunk to a small one before it's shown. The first run found a real bug in `examples/orders.jabr`: nothing stopped prices from being negative, so `ensures result >= 0.0` could fail.

```
FAIL  contracts of fn total  (examples/orders.jabr:6)
      examples/orders.jabr:7:18: error[E0302]: ensures failed for fn total: result >= 0.0
        input: o = Order(id: 0, items: [Item(name: "", price: -0.01, qty: 1)], paid: false)
        result: -0.01
```

With prices typed as `type Price = float where it >= 0.0`, it passes: `PASS  contracts of fn total (100 random inputs)`. Inputs are random but repeatable (the sequence depends only on the function's name). A call that takes more than 0.1 s, or recurses deeper than the interpreter allows, is skipped, and later inputs are kept smaller. Functions with function-typed, `any` or `bytes` parameters aren't tested.

Example of errors found before running:

```
demo.jabr:5:3: error[E0705]: this match doesn't handle Dot
demo.jabr:9:29: error[E0602]: User has no field or function 'emial'
  fix: did you mean 'email'?
demo.jabr:11:47: error[E0403]: can't use `*` on int? and int
  fix: this value might be none: handle it with `?`, `match`, or unwrap_or(value, default)
demo.jabr:13:36: error[E0401]: return value of fn labels: expected [str], got [int]
```

## Documentation

`website/pages/` holds the documentation: the language chapter by chapter, the tools, every built-in function and every error code. This makes the website from it, in `website/out/`:

```powershell
python website\build.py
```

It runs every example with the interpreter and natively, and stops if one fails, if the two disagree, if a link goes nowhere, or if a built-in function or error code isn't documented. `--quick` reruns only the examples that changed. To read the result, run `python -m http.server -d website/out 8000` and open http://localhost:8000.

`python website\deploy.py` builds the site and shows what would be published; with `--push` it publishes to the `gh-pages` branch.

## Releases

`python tools\release.py` builds the Windows download in `dist/` and tests it in an empty folder, with nothing but Windows on the `PATH`. [CHANGELOG.md](CHANGELOG.md) lists what each release brings.

## Layout

| Path | Contents |
|---|---|
| `jabr/lexer.py` | Text to tokens, including indentation |
| `jabr/parser.py` | Tokens to syntax tree |
| `jabr/checker.py` | Static effect checks |
| `jabr/typecheck.py` | Static type checker: inference, exhaustive match, none checks |
| `jabr/prove.py` | Contract proofs with Z3 |
| `jabr/jsonlib.py` | JSON parser and writer (the native runtime follows the same rules) |
| `jabr/props.py` | Contract tests with random inputs (run by `jabr test`) |
| `jabr/interp.py` | Evaluator with type, contract and effect checks |
| `jabr/stdlib.py` | Built-in functions |
| `examples/` | Example programs, each with tests |
| `tests/` | Interpreter test suite: `python -m unittest discover tests` |
| `jabrc/` | Native toolchain in Rust: `jabr check`, `jabr run` via Cranelift, and `jabr build` |
| `jabrc/rt/` | Runtime of native programs (values, builtins, garbage collector), also built as `libjabr_rt.a` |
| `tests/compare_native.py` | Checks the native and Python checkers agree |
| `tests/compare_native_run.py`, `tests/native/` | Checks native code and the interpreter give the same results |
| `tests/fuzz.py` | Random programs, compared across the interpreter, native code and WebAssembly |
| `tests/compare_wasm.py`, `tests/wasm/`, `jabrc/wasm/` | The WebAssembly target: checks it against native code; the host functions (`host.mjs`) and the Node runner |
| `jabrc/src/form.rs`, `jabrc/src/form.html`, `tests/test_form.mjs` | Web forms (`jabr build --form`), and their test |
| `jabrc/src/js.rs`, `tests/test_js.mjs`, `tests/js/` | JavaScript packages (`jabr build --js`), and their test |
| `jabrc/web/`, `playground/`, `tests/test_web.mjs` | The front end for the browser, the playground page, and its test |
| `website/` | The documentation site: pages, generator (`build.py`) and publishing (`deploy.py`) |
| `tools/release.py` | Makes and tests the Windows download |
| `tools/vscode.py` | Makes and tests the VS Code extension |
| `registry/index.toml` | The package registry: names and git URLs |
| `packages/` | The packages kept in this repository: `text`, `csv`, `dates` |
| `bench/` | Speed benchmarks of other languages |
| `bench/tokens/` | Token benchmark: 15 programs in Jabr and Python |
| `bench/ai/` | AI-correctness benchmark: does a model write working Jabr as often as working Python? (`python bench/ai/run.py --dry-run`) |

## License

MIT. See [LICENSE](LICENSE).
