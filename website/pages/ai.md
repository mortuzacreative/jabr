# Jabr with AI agents

How to have an AI model write Jabr, and how its errors help the model fix its own code.

## Teach the model the language

Models haven't seen much Jabr. Give them the documentation in one plain-text file:

- [llms-full.txt](llms-full.txt): all of these pages.
- [llms.txt](llms.txt): a list of the pages, for tools that fetch what they need.

If you have little room, this summary is enough for small programs:

```text
Jabr: indentation-based (2 spaces), statically typed, no classes, null or exceptions.
let x = 1 / var y = 2           immutable / mutable
fn f(a: int) -> int = a + 1     one expression after `=`
fn g(a: int) -> int             or an indented block without `=`; the last line is the result
fn h(xs: [a], d: a) -> a        a lowercase letter is any type; n is int or float
fn k(x: int, by: int = 1) -> int = x + by  default value: k(5), k(5, 2), k(5, by: 2)
fn p(s: str) -> none uses io = print(s)    effects: io, fs, net, db
type User = {name: str, age: int}          record: User("Ada", 36), u with age: 37
type Shape = Circle(r: float) | Dot        sum type; match must cover every case
type Pos = int where it > 0                type with a rule
match x                                    arms: `Circle(r) -> ...`, `[a, ..rest] -> ...`, `_ -> ...`
if a then b else c                         expression; blocks leave out `then`
T? is a T or none; T ! E is Ok(T) or Err(E); x? passes none/errors up; unwrap_or(x, default)
xs | where (x -> x > 1) | map .name | sort     pipelines: x | f a means f(x, a)
x.f calls f(x); "text {expr}"; / gives a float, div(a, b) an int
for x in xs / while c, then a block        `break` and `continue` work: if x < 0 then continue
requires/ensures go under the signature, before `=` or the body
test "name" + indented block whose last line is a bool
```

## The loop

1. The model writes the program, with signatures, contracts and a few tests.
2. `jabr check FILE --json` finds what's wrong without running anything.
3. The model fixes what it lists, and repeats until there are no errors.
4. `jabr test FILE --json` runs the tests, and looks for inputs that break a contract.

Step 2 is safe with code you haven't read, because nothing runs. Before you run it, look at the [`uses`](effects.md) in the signatures to see what the program can touch.

## Machine-readable output

Add `--json` to `run`, `check`, `test` or `prove`. For this program:

```jabr error E0602
type User = {email: str}

fn contact(u: User) -> str = u.emial
```

`jabr check main.jabr --json` gives:

```json
{
  "ok": false,
  "errors": [
    {
      "file": "main.jabr",
      "line": 3,
      "col": 31,
      "code": "E0602",
      "msg": "User has no field or function 'emial'",
      "fix": "did you mean 'email'?"
    }
  ]
}
```

| Field | |
|---|---|
| `code` | Stable, and explained under [Error codes](error-codes.md) |
| `msg` | What's wrong |
| `fix` | A suggestion, when there is one |
| `line`, `col` | Where, counted from 1 |
| `values` | For a broken contract, the values that broke it |
| `trace` | For an error while running, the calls that led to it |

The checker reports all the errors it finds, not only the first, so the model can fix them in one go. A syntax error is the exception: reading stops there.

## Why the language fits

- **One way to do things.** There are few choices of style, so there's less to get inconsistent.
- **Types and effects are written where they matter,** in signatures. The rest is inferred.
- **Mistakes are loud.** Forgotten cases, missing values, overflow and mixed-up types are errors, not odd results.
- **Contracts catch what types can't.** A model can state a rule, then have it proven or tested.

On fifteen small programs, Jabr took 10% fewer tokens than Python with type hints, and 18% fewer than Python written to check the same things. The [benchmark](https://github.com/mortuzacreative/jabr/tree/main/bench/tokens) counts with OpenAI's `o200k_base` tokenizer. It measures length, not whether models write Jabr more correctly; that hasn't been measured yet.
