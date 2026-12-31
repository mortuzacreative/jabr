# A tour of Jabr

The whole language in about twenty minutes. Each section links to the page with the details.

## Values and names

```jabr
let name = "Ada"
var count = 0
count += 1
print("hello {name}, count is {count}")
print(7 / 2, div(7, 2), 2 + 3 * 4, "ab" + "cd", [1, 2] + [3])
```

- `let` names can't change. `var` names can.
- Anything in `{...}` inside a string is evaluated.
- `/` always gives a float. `div` divides whole numbers.
- Blocks are indented with two spaces.

More: [Values and variables](values.md).

## Functions and types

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

- A function that is one expression uses `=`. A longer body is an indented block without `=`, and its last line is the result.
- `User` is a record. `Shape` is a sum type: a value is one of its variants.
- `with` makes a changed copy.
- Parameters and results always have written types. Inside functions, types are inferred.

More: [Functions](functions.md), [Types](types.md).

## Lists and pipelines

```jabr
let scores = [70, 95, 82, 60, 88]
print(scores | where (s -> s >= 80) | map (s -> s + 5) | sort)
print(scores | sum, scores | max, len(scores), scores[0], scores[-1])

let words = "the cat and the hat"
print(words.split | count_by, words.split | sort | unique)
```

- `xs | f a` means `f(xs, a)`, so steps read from left to right.
- `xs.f` also calls `f(xs)`, so `words.split` is `split(words)`.
- `.name` alone is short for `x -> x.name`.

More: [Lists, maps and tuples](collections.md), [Pipelines](pipelines.md).

## Pattern matching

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

A `match` must handle every case. If one is missing, you're told which, before the program runs:

```jabr error E0705
type Light = Red | Yellow | Green

fn next(l: Light) -> Light =
  match l
    Red -> Green
    Green -> Yellow
```

More: [Pattern matching](matching.md).

## Missing values and errors

There's no null and there are no exceptions. A value that may be missing has type `T?`. An operation that may fail returns `T ! E`.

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

- Returning a `ParseErr` from this function makes an error. Anything else is a success.
- `?` passes an error up to the caller.

More: [Missing values and errors](errors.md).

## Contracts

```jabr
type Pos = int where it > 0
type Account = {owner: str, balance: int}

fn withdraw(acct: Account, amt: Pos) -> Account
  requires amt <= acct.balance
  ensures result.balance == acct.balance - amt
  = acct with balance: acct.balance - amt

print(withdraw(Account("ada", 100), 30))
```

`requires` is what the caller must provide, `ensures` is what the function promises, and `Pos` is a type with a rule. Jabr proves these where it can and checks the rest while the program runs. More: [Contracts](contracts.md).

## Tests

```jabr test
fn slug(title: str) -> str = title.lower.split | join "-"

test "spaces become dashes"
  slug("Hello big World") == "hello-big-world"

test "no words, no dashes"
  slug("  ") == ""
```

Tests sit beside the code. A test passes when its last line is `true`. More: [Testing](testing.md).

## Effects

```jabr
fn report(path: str) -> none uses fs, io =
  match read_file(path)
    Ok(text) -> print("{len(text.lines)} lines")
    Err(e) -> print("can't read {path}: {e}")

report("does_not_exist.txt")
```

`uses fs, io` says this function touches files and prints. Leaving it out is an error, so you can trust a signature that doesn't have it. More: [Effects](effects.md).

## A small program

Files, JSON and arguments, together:

```jabr
type Task = {text: str, done: bool}

fn to_task(j: Json) -> Task? =
  match (json_get(j, "text"), json_get(j, "done"))
    (JStr(t), JBool(d)) -> Task(t, d)
    _ -> none

fn main() -> none uses io
  let text = r"""[{"text": "write docs", "done": true}, {"text": "ship", "done": false}]"""
  match parse_json(text)
    Ok(JList(items)) ->
      for t in items | map to_task | somes
        print("[{if t.done then "x" else " "}] {t.text}")
    _ -> print("not the JSON I expected")
```

`main` runs after the file's top-level code. There are complete programs on the [Example programs](examples.md) page.
