# Jabr — a compact, AI-first language (draft v0.1)

> **Jabr** (file extension `.jabr`) is named after *al-jabr*, from the book by Muhammad ibn Musa al-Khwarizmi (c. 820 CE) that gave us the word "algebra". "Algorithm" comes from his own name (Latin *Algoritmi*). *Al-jabr* means "restoring" or "completing", which suits a language whose compiler checks and completes what the AI writes.

## 1. Goals

1. **Few tokens.** Common English keywords (usually 1 token each), minimal punctuation, no boilerplate.
2. **Easy for AI to get right.** One obvious way to do each thing, no hidden behavior, strong inferred types.
3. **Checkable.** Contracts (`requires` / `ensures`) and refinement types catch AI mistakes at compile time where possible, at runtime otherwise.
4. **Readable by humans.** A Python or TypeScript developer should read it on day one.
5. **Fast.** Compiles to native code; no garbage-collector pauses in hot paths (reference counting + value semantics).
6. **AI-friendly tooling.** Compiler errors are available as JSON with a suggested fix.

Non-goals: full formal proofs (see Anthropic's Rattle for that), metaprogramming, operator overloading, inheritance.

---

## 2. Lexical rules

- Blocks are **indentation-based** (2 spaces). No braces, no semicolons.
- Comments: `# like this`
- Identifiers: `snake_case` for values/functions, `PascalCase` for types. Enforced by the compiler.
- Strings: `"text {expr} interpolated"`. Raw: `r"..."`. Multi-line: `"""..."""`.
- Numbers: `42`, `3.14`, `1_000_000`, `0xff`.
- A line that starts with `|` continues the line before it (for long pipelines). Inside `( )`, `[ ]` and `{ }`, line breaks are ignored.

### Keywords (22 total)

```
fn  let  var  if  then  else  match  for  in  while
break  continue  return  type  use  pub  requires  ensures  where  test  uses  with
```

Literals: `true false none`. Operators: `and or not` (words, not `&& || !`).

---

## 3. Types

| Type | Meaning |
|---|---|
| `int`, `float`, `bool`, `str`, `bytes` | primitives (`int` is 64-bit, overflow is an error) |
| `[T]` | list |
| `{K: V}` | map; `K` can't be or hold a list or a map (E0412, found by the checker), but it can be a tuple or a record |
| `T?` | optional (`none` or a value) — there is no null; an optional of an optional is just `T?` |
| `T ! E` | result: success `T` or error `E` |
| `(A, B)` | tuple |
| `A -> B` | function |

### Records and sum types

```
type User = {name: str, email: str, active: bool}

type Shape =
  Circle(r: float)
  Rect(w: float, h: float)
```

### Refinement types (checked contracts on a type)

```
type Pos = int where it > 0
type Email = str where it.contains("@")
type Percent = float where 0.0 <= it and it <= 100.0
```

Types are **inferred** inside functions; function signatures are **always written** (they are the contract the AI and the human both read).

### Operators

- `+ - * %` on numbers; `+` also joins two strings or two lists.
- `/` always gives a `float`. Use `div(a, b)` for whole-number division.
- An `int` is accepted where a `float` is expected; nothing else converts implicitly.
- An `if` without `else` gives none when the condition is false, so its type is `T?`.
- A function without `->` returns none, as with `-> none`. Giving any other value is an error (E0401).
- `pow` of two ints is an int, so a negative exponent is an error (E0420); with a float it gives a float.
- `==` between different types (say `1 == "1"`) is an error, not `false`.
- `if`, `while`, `and`, `or`, `not` need real `bool` values; there is no "truthiness".
- `xs[i]` indexes lists and strings from 0; a negative index counts from the end (`xs[-1]` is the last item, `xs[-len(xs)]` the first). Anything outside `-len <= i < len` is an error (E0708); `get(xs, i)` gives none instead.

---

## 4. Bindings

```
let x = 10          # immutable (default)
var count = 0       # mutable
count += 1
```

Values have **value semantics**: `let b = a` copies (copy-on-write under the hood). No shared mutable aliasing, so no hidden side effects.

---

## 5. Functions

```
# expression body
fn square(x: int) -> int = x * x

# block body: last expression is the result
fn grade(score: int) -> str
  if score >= 90 then "A"
  else if score >= 75 then "B"
  else "C"
```

A block ends the expression it belongs to: a line after it that starts with `(`, `[` or `-` is a new expression.

Lambdas: `x -> x * 2`, or `(acc, x) -> acc + x` for several parameters. Field shorthand: `.email` means `u -> u.email`. A lambda shares the variables around it: it sees later changes to a `var`, and can change it. A lambda with several parameters where a one-argument function is expected takes a tuple apart: `pairs | map ((name, n) -> "{name}: {n}")`.

Record update: `user with active: false`.

Named arguments: `User(name: "Ada", email: "a@x.com", active: true)`.

Default values: `fn greet(name: str, greeting: str = "Hello") -> str`. Parameters with a default come last, and a call can leave them out. The default is worked out at each call that does, after the arguments, in the function's module and with its effects; it can use the parameters before it. Used as a value, a function takes all its arguments.

**Dot calls:** `x.f` calls any function `f` with `x` as its first argument, unless `x` is a record with a field `f`. So `s.lower` is `lower(s)`, `s.split(",")` is `split(s, ",")`, and `order.total` calls your own `total(order)`. There are no methods or classes; this one rule replaces them.

---

### Generic functions

```
fn first_or(xs: [a], fallback: a) -> a = unwrap_or(first(xs), fallback)
fn limit(x: n, hi: n) -> n = if x > hi then hi else x
```

A single lowercase letter in a signature is a type variable, as in the built-in functions' signatures, and `n` must be a number. Letters in the result or the body must be in a parameter. The body is checked once, with each letter as a type nothing is known about; each use then picks the types. The interpreter runs one body; native code and WebAssembly compile a copy per set of types (`jabrc/src/lower.rs`). Types can't have letters yet.

## 6. Pipelines

`a | f b` means `f(a, b)`. Pipelines are the preferred style for data work.

```
fn active_emails(users: [User]) -> [str] =
  users | where .active | map .email.lower
```

Pipelines bind tighter than comparisons, so `xs | count > 0` means `(xs | count) > 0`.

Arguments after a pipe function are separated by spaces, so a call inside them needs its `(` touching the name: `xs | reduce 0 ((acc, x) -> acc + x)` passes `0` and the lambda.

Standard pipeline functions: `map where sort sort_by sort_desc sort_desc_by group_by count_by take skip first last sum count any all find reduce zip enumerate flat unique reverse join min max somes`. `somes` keeps the values of a list of optionals and drops the `none`s: with `let xs: [int?] = [1, none, 3]`, `xs | somes` is `[1, 3]`.

---

## 7. Control flow

```
match shape
  Circle(r) -> 3.14159 * r * r
  Rect(w, h) -> w * h

for u in users
  print("{u.name}")

var i = 0
while i < 10
  i += 1
```

`break` leaves the innermost loop and `continue` starts its next round. Like `return`, they can follow `then`, `else` or an arm's `->` on the same line (`if x < 0 then continue`), and give no value, so `let n = if ok then 1 else break` has type `int`. A lambda can't leave a loop around it (E0714).

`match` must be exhaustive: every variant of a sum type, `Ok` and `Err` of a result, `true` and `false`, or a `_` arm. The checker reports missing cases before running, including nested ones like `Err(Bad)`. Patterns: literals, `_`, names, `Variant(a, b)`, `(a, b)` tuples, and `Ok(x)` / `Err(e)`.

Lists match by shape: `[]` (empty), `[a, b]` (exactly two items), `[first, ..rest]` (one or more; `rest` is the list after them, and `..` alone ignores it). An arm can have a guard, `pattern if cond -> ...`, and applies only when `cond` is true:

```
match args()
  ["add", ..words] if len(words) > 0 -> add(words | join(" "))
  ["done", n] -> done(n)
  [] -> usage()
  _ -> usage()
```

For exhaustiveness, a guarded arm counts for nothing (its condition may be false). List patterns cover lengths: `[]` and `[x, ..rest]` together cover every list; the checker names a missing case such as "an empty list" or "lists with 2 or more items".

---

## 8. Errors

No exceptions. Functions that can fail return `T ! E`. Postfix `?` returns the error early.

```
type IoErr = NotFound(path: str) | Denied(path: str)

fn load_config(path: str) -> Config ! IoErr uses fs =
  read_file(path)? | parse_config
```

A `T ! E` function just returns either value: returning an `E` makes `Err(e)`, anything else makes `Ok(value)`. Callers handle it with `match` or `unwrap_or`:

```
match load_config("app.cfg")
  Ok(cfg) -> start(cfg)
  Err(NotFound(p)) -> print("missing {p}")
  Err(e) -> print("failed: {e}")

let port = unwrap_or(parse_port(text), 8080)
```

Everything is evaluated in the order it's written: arguments before the call (both arguments of `unwrap_or`, and all of `print`'s before it prints), and a map's key before its value. In an assignment the right side comes first, then the place it goes to.

`?` also works on optionals: in a function returning `T?`, `first(xs)?` returns `none` early when the list is empty.

---

## 9. Effects

A function declares what it touches with `uses`. Pure is the default.

| Effect | Meaning |
|---|---|
| `fs` | file system |
| `net` | network |
| `io` | console, env, clock, random |
| `db` | database |

```
fn fetch_user(id: int) -> User ! HttpErr uses net = ...
```

Direct calls are checked before the program runs. A function value has no effects in its type, so what it does is checked when it's called, against the innermost running function's `uses` (E0501). Compiled code does this only in lambdas and functions used as values: native code finds the running function in the call trace, and WebAssembly keeps it in a global when the program has a function value with effects.

Calling a `uses net` function from one that doesn't declare `net` is a compile error. An AI (or reviewer) can see what a function does to the outside world from its signature alone.

---

## 10. Contracts

```
fn withdraw(acct: Account, amt: Pos) -> Account
  requires amt <= acct.balance
  ensures result.balance == acct.balance - amt
  = acct with balance: acct.balance - amt
```

Contracts are checked in three tiers, strongest first:

1. **Static (SMT):** the compiler sends simple arithmetic/logic contracts to the Z3 solver. Proven → no runtime cost. Disproven → compile error with a counterexample.
2. **Generated tests:** contracts the solver can't decide become property-based tests (random inputs that satisfy `requires`, check `ensures`). Run by `jabr test`.
3. **Runtime:** remaining checks run in debug builds; `--release` can keep or drop them per module.

Tier 1 is implemented (`jabr/prove.py`, `jabr prove FILE`). It reasons about `int` and `bool` values, records of them, arithmetic, comparisons, `and`/`or`/`not`, `if`, `with`, `let`, early-`return` guards, and `abs`/`min`/`max`. A call's result is assumed to satisfy the callee's `ensures`, so proofs work function by function. Floats are left to runtime, because Z3's real numbers don't round like machine floats. A counterexample inside a loop, `match` arm or lambda is not reported as an error, since a condition the prover can't see might rule it out; those contracts stay at runtime.

Tier 2 is implemented too (`jabr/props.py`, run by `jabr test`). Each pure function with an `ensures` the prover didn't prove, or with a refinement-typed result, gets 100 random inputs built from its parameter types. Inputs that break `requires` are skipped. A false `ensures`, a result that doesn't fit the return type, or any other runtime error (overflow, division by zero, a callee's `requires`) fails the test. The input is then shrunk and reported with the error.

---

## 11. Tests

Tests live next to the code.

```
test "active emails are lowercase"
  let users = [User("A", "A@X.COM", true), User("B", "b@x.com", false)]
  active_emails(users) == ["a@x.com"]
```

A test passes if its last expression is `true`.

---

## 12. Modules

One file = one module. Only `pub` items are exported.

```
use std.http
use app.models (User, Account)
```

`use a.b` loads `a/b.jabr` next to the importing file. When `a` is a dependency in the nearest `jabr.toml`, it loads from that package instead: `use a` is the package's `lib.jabr`, and `use a.b` is its `b.jabr`. Dependencies come from git (pinned in `jabr.lock` by `jabr deps`) or from a local path.

---

## 13. AI-friendly compiler output

`jabr check --json` emits:

```json
{
  "file": "bank.jabr", "line": 4, "col": 3,
  "code": "E0310",
  "msg": "ensures may fail",
  "counterexample": {"acct.balance": 5, "amt": 7},
  "fix": "add `requires amt <= acct.balance`"
}
```

Error codes are stable, so an agent can look them up and learn from them.

---

## 14. Grammar sketch (EBNF, partial)

```
module    = { item } ;
item      = fn_def | type_def | test_def | use_def ;
fn_def    = ["pub"] "fn" IDENT "(" params ")" "->" type [ "uses" effects ]
            { contract } ( "=" expr | NEWLINE block ) ;
contract  = ("requires" | "ensures") expr { "," expr } ;
type_def  = ["pub"] "type" TYPE_IDENT "=" ( type [ "where" expr ] | variants ) ;
test_def  = "test" STRING NEWLINE block ;
expr      = pipe ;
pipe      = logic { "|" call_tail } ;
logic     = compare { ("and" | "or") compare } ;
...
```

---

## 15. Compiler architecture (recommended)

**Write the compiler in Rust.** It's fast, has the best libraries for every stage below, and the final tool is a single binary.

```
source ──► lexer ──► parser ──► AST ──► name resolution
       ──► type inference (bidirectional + HM)
       ──► effect check ──► contract check (Z3)
       ──► Jabr IR (SSA)
       ──► backend: Cranelift (dev) │ LLVM (release, later)
```

| Stage | Library |
|---|---|
| Lexer | `logos` |
| Parser | hand-written recursive descent (best error messages) |
| Diagnostics | `ariadne` (human) + serde JSON (AI) |
| Contracts | `z3` crate |
| Dev backend | **Cranelift** — compiles very fast, so the AI write→check→run loop stays quick |
| Release backend | **LLVM** via `inkwell` — best optimized output; add once the language is stable |
| Editor support | LSP via `tower-lsp` |

### Why this backend choice

| Option | Compile speed | Runtime speed | Effort | Verdict |
|---|---|---|---|---|
| Tree-walking interpreter | instant | slow | low | **Phase 1 only** (prove the syntax) |
| Cranelift | very fast | good (~70–85% of LLVM) | medium | **Default** |
| LLVM | slow | best | high | **Release builds, later** |
| Transpile to C / Rust | slow (via their compiler) | best | low–medium | fallback if time is short |
| WebAssembly | fast | good | medium | add as a second target for browser use |

---

## 16. Roadmap

| Phase | Deliverable |
|---|---|
| 0 | **Token benchmark:** 10 programs in Python vs Jabr, counted with a real tokenizer. Go/no-go. — **Run:** Jabr used 6% fewer tokens, then 11% after adding `count_by`, `is_digits` and descending sorts (target was 20–40%). Against Python with the same safety checks, Jabr uses **21% fewer tokens**. Round 4 added five programs for argument dispatch, JSON, log parsing, list recursion and last items: over all 15 programs, 9% fewer than plain Python and 18% fewer than same-safety Python. See `bench/tokens/ANALYSIS.md`. |
| 1 | Lexer, parser, interpreter, `jabr run` — **done** as a Python reference interpreter (`jabr/`). Includes runtime type, contract and refinement checks, static effect checks, `jabr test`, and `--json` errors. |
| 2 | Type inference, effects, `jabr check --json` — **done** (`jabr/typecheck.py`): local type inference with unification, exhaustive `match`, and optional/none checks, all before running. |
| 3 | Contracts with Z3 + generated property tests — **done:** Z3 proofs (`jabr prove`) and random-input contract tests with shrinking (`jabr test`), in both toolchains, with the same results. |
| 4 | Cranelift native backend — **started:** the Rust front end (`jabrc/`: lexer, parser, type checker, effects, modules) runs `jabr check` natively, with results identical to the Python version on 96 programs. **Cranelift JIT code generation started:** `jabr run` compiles int/float/bool/str and lists, functions, loops, contracts and inlined pipelines to machine code; fib(32) runs in about 31 ms and a 10M sieve in about 85 ms (bool lists use a byte per item; list checks are hoisted out of loops that allocate nothing). Records, tuples, sum types, `match`, optionals, results and maps are native too; every example and benchmark program runs natively. Memory is reclaimed by a conservative garbage collector. `jabr build` compiles ahead of time: Cranelift writes an object file, linked with the runtime library into a 1 MB executable that starts in about 17 ms. Modules (`use`), function values (closures), `jabr test` and the standard library (files, arguments, JSON, HTTP) are native too, and native errors list the calls that led to them, as the interpreter's do. **Done**, including contract proofs and random-input contract tests. |
| 5 | LSP, formatter (`jabr fmt`, one canonical style), package manager — **started:** `jabr fmt` (native) writes the canonical layout and checks that the meaning is unchanged; `jabr lsp` is a language server with errors as you type, formatting, an outline, hover (types), go to definition (across modules) and completion (`editors/README.md`). A package manager: `jabr.toml`, git, path and registry dependencies, version ranges over release tags, `jabr deps` with `jabr.lock`, `jabr add`, `jabr search`, `jabr new`. Quick fixes in the editor for the fixes that are mechanical, find references, and a rename that proves it changed nothing else. First packages: `text`, `csv`, `dates` (`packages/`). **Done.** |
| 6 | LLVM release backend, WebAssembly target — **WebAssembly done:** `jabr build --wasm` compiles everything but files, JSON and the network, with garbage collection and the same output and errors as native code on every program it builds (`tests/compare_wasm.py`). The front end runs in the browser too: `playground/` checks, formats, compiles and runs programs in the page. |

---

## 17. Full example

```
use std.http

type Price = float where it >= 0.0
type Item = {name: str, price: Price, qty: Pos}
type Order = {id: int, items: [Item], paid: bool}

fn total(o: Order) -> float
  ensures result >= 0.0
  = o.items | map (i -> i.price * i.qty) | sum

fn unpaid_totals(orders: [Order]) -> [(int, float)] =
  orders | where not .paid | map (o -> (o.id, total(o))) | sort_by .1

fn fetch_orders(url: str) -> [Order] ! HttpErr uses net =
  http.get(url)?.json

test "total sums items"
  let o = Order(1, [Item("pen", 2.0, 3), Item("pad", 5.0, 1)], false)
  total(o) == 11.0
```
