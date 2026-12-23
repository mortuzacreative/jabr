# Getting started with Jabr

This guide takes about twenty minutes. Every example is a complete program: save it as a `.jabr`
file and run it. (`tests/test_guide.py` runs them all, so they stay correct.)

## 1. Install and run

Jabr has two toolchains that behave the same way:

- **The interpreter** needs Python 3.10 or later: `python -m jabr run hello.jabr` from this folder
  (or `jabr.cmd run hello.jabr` on Windows).
- **The native toolchain** compiles to machine code. Build it once with Rust's GNU toolchain:
  `cd jabrc` then `cargo build --release`. Then `jabrc\target\release\jabr.exe run hello.jabr`.

The native toolchain also has `jabr build` (a standalone `.exe`), `jabr fmt` and `jabr lsp`. Contract
proofs and random-input contract tests run in the interpreter's toolchain.

## 2. Values and names

```jabr
let name = "Ada"
var count = 0
count += 1
print("hello {name}, count is {count}")
print(7 / 2, div(7, 2), 2 + 3 * 4, "ab" + "cd", [1, 2] + [3])
```

- `let` names can't change; `var` names can.
- Text in `{...}` inside a string is evaluated (`\{` writes a brace).
- `/` always gives a float; `div` divides whole numbers.
- Blocks are indented with 2 spaces.

## 3. Functions and types

```jabr
type User = {name: str, age: int}
type Shape = Circle(r: float) | Rect(w: float, h: float)

fn area(s: Shape) -> float =
  match s
    Circle(r) -> 3.14159 * r * r
    Rect(w, h) -> w * h

fn birthday(u: User) -> User = u with age: u.age + 1

let ada = User("Ada", 36)
print(birthday(ada), area(Rect(2.0, 3.0)), ada.name)
```

- A function with one expression uses `=`. A longer body is an indented block without `=`; its
  last line is the result.
- Records (`{...}`) and sum types (`A | B(x: T)`) are values: `with` makes a changed copy.
- Every parameter and result has a type. Inside functions, types are inferred.

## 4. Lists and pipelines

```jabr
let scores = [70, 95, 82, 60, 88]
print(scores | where (s -> s >= 80) | map (s -> s + 5) | sort)
print(scores | sum, scores | max, len(scores), scores[0], scores[-1])

let words = "the cat and the hat"
print(words.split | count_by, words.split | sort | unique)
print(words.upper, words.split(" ") | map .len)
```

- `xs | f a` means `f(xs, a)`: steps read left to right.
- `.name` is short for `x -> x.name`, and `xs.f` calls `f(xs)`.
- `xs[-1]` is the last item. Out of range is an error; `get(xs, i)` gives none instead.
- A lambda with several parameters takes a tuple apart: `pairs | map ((k, v) -> "{k}={v}")`.
- `xs | somes` keeps the values of a list of optionals and drops the `none`s.

## 5. Pattern matching

```jabr
fn describe(xs: [int]) -> str =
  match xs
    [] -> "empty"
    [x] -> "just {x}"
    [a, b] if a > b -> "two, going down"
    [first, ..rest] -> "{first} and {len(rest)} more"

for xs in [[], [5], [3, 1], [1, 2, 3]]
  print(describe(xs))
```

`match` must handle every case. The checker tells you what's missing before the program runs:

```jabr
# error E0705
type Light = Red | Yellow | Green

fn next(l: Light) -> Light =
  match l
    Red -> Green
    Green -> Yellow
```

## 6. Missing values and errors

There's no null and there are no exceptions. A value that may be missing is `T?`; an operation
that may fail returns `T ! E`.

```jabr
type ParseErr = Empty | NotANumber(text: str)

fn parse_age(text: str) -> int ! ParseErr =
  if text == "" then Empty
  else if text.is_digits then int(text)
  else NotANumber(text)

fn total_age(a: str, b: str) -> int ! ParseErr =
  parse_age(a)? + parse_age(b)?

for (a, b) in [("30", "12"), ("30", ""), ("x", "1")]
  match total_age(a, b)
    Ok(n) -> print("total {n}")
    Err(Empty) -> print("an age is missing")
    Err(NotANumber(t)) -> print("not a number: {t}")

print(get({"a": 1}, "b"), unwrap_or(get({"a": 1}, "b"), 0))
```

- Returning an `E` value from a `T ! E` function makes an error; anything else is `Ok`.
- `?` passes an error (or none) up to the caller.

## 7. Contracts

```jabr
type Pos = int where it > 0
type Account = {owner: str, balance: int}

fn withdraw(acct: Account, amt: Pos) -> Account
  requires amt <= acct.balance
  ensures result.balance == acct.balance - amt
  = acct with balance: acct.balance - amt

test "withdraw lowers the balance"
  withdraw(Account("x", 10), 4).balance == 6

print(withdraw(Account("ada", 100), 30))
```

- `requires` is checked on every call and `ensures` on every result; a refinement type (`Pos`)
  is checked wherever a value gets that type.
- `jabr prove FILE` proves contracts for every input with Z3, when it can.
- `jabr test FILE` runs `test` blocks, then calls each function that has an unproven contract with
  100 random inputs, and shrinks any input that breaks it to a small one.

## 8. Effects

A function that reads files, prints or uses the network must say so:

```jabr
fn report(path: str) -> none uses fs, io =
  match read_file(path)
    Ok(text) -> print("{len(text.lines)} lines")
    Err(e) -> print("can't read {path}: {e}")

report("does_not_exist.txt")
```

The effects are `io` (printing, input, `args`, `env`), `fs` (files), `net` (HTTP) and `db`.
Leaving one out is an error before the program runs, so you can see what a function may touch
from its first line.

## 9. A small tool

Files, JSON and command-line arguments together:

```jabr
type Task = {text: str, done: bool}

fn to_task(j: Json) -> Task? =
  match (json_get(j, "text"), json_get(j, "done"))
    (JStr(t), JBool(d)) -> Task(t, d)
    _ -> none

fn main() -> none uses io
  let text = "[\{\"text\": \"write docs\", \"done\": true\}, \{\"text\": \"ship\", \"done\": false\}]"
  match parse_json(text)
    Ok(JList(items)) ->
      let tasks = items | map to_task | somes
      for t in tasks
        print("[{if t.done then "x" else " "}] {t.text}")
      print("arguments: {args()}")
    _ -> print("bad JSON")
```

`examples/todo.jabr` and `examples/logstat.jabr` are complete versions of tools like this one.
Pass arguments with `jabr run app.jabr one two`; after `--` they go to the program as they are
(`jabr run app.jabr -- --json`).

## 10. Tools

- `jabr check FILE`: all the checks, without running. Add `--json` for tools and AI agents.
- `jabr fmt FILE...`: rewrite files in the one canonical layout; `--check` only reports.
- `jabr build FILE`: a standalone executable (about 1 MB) that needs nothing installed.
- `jabr lsp`: a language server, so editors show errors as you type, types on hover, go to
  definition, find references, rename and completion. Setup: [editors/README.md](editors/README.md).
- `jabr test FILE`, `jabr prove FILE`: tests and proofs, as above.

The full language is in [SPEC.md](SPEC.md).
