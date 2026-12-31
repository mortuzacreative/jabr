# Pattern matching

`match` picks an arm by the shape of a value and takes it apart at the same time.

## The basics

```jabr
type Payment =
  Cash
  Card(number: str, fee: float)
  Transfer(bank: str)

fn describe(p: Payment) -> str =
  match p
    Cash -> "in cash"
    Card(n, fee) if fee > 0.0 -> "card {n}, fee {fee}"
    Card(n, _) -> "card {n}"
    Transfer(bank) -> "from {bank}"

for p in [Cash, Card("1234", 0.5), Card("9", 0.0), Transfer("Nord")]
  print(describe(p))
```

Arms are tried from top to bottom, and the first that fits is used. `match` gives a value, so all arms have the same type. An arm can also be an indented block.

## Every case, always

A `match` has to cover everything. If you add a variant to a type later, the checker lists every `match` that now misses it.

```jabr error E0705
fn load(text: str) -> str =
  match parse_json(text)
    Ok(JStr(s)) -> s
    Ok(JNum(n)) -> str(n)
```

`_` matches anything, for when you really don't care about the rest. It also hides new cases, so list the variants when there are only a few.

## Patterns

| Pattern | Matches |
|---|---|
| `_` | anything |
| `name` | anything, and names it |
| `5`, `"add"`, `true`, `none` | that value |
| `Circle(r)`, `Red` | a variant, taking its fields apart |
| `Ok(x)`, `Err(e)` | a [result](errors.md) |
| `(a, b)` | a tuple |
| `[]` | an empty list |
| `[a, b]` | a list with exactly two items |
| `[first, ..rest]` | one or more items; `rest` is the list after the first |
| `[first, ..]` | one or more items, ignoring the rest |
| `pattern if condition` | the pattern, when the condition is also true |

Patterns go inside each other: `Err(Missing(key))`, `[("admin", id), ..]`.

## Lists

```jabr
fn run(words: [str]) -> str =
  match words
    ["add", ..rest] if len(rest) > 0 -> "adding {rest | join " "}"
    ["add"] -> "add what?"
    ["done", n] -> "done with {n}"
    [] -> "usage: add TEXT | done N"
    [other, ..] -> "I don't know '{other}'"

for line in ["add buy milk", "add", "done 3", "", "dance"]
  print(run(line.split))
```

`[]` and `[x, ..rest]` together cover every list. This is a good way to read command-line arguments, and to write recursion over a list.

## Optionals

After a `none` arm, the other arms see the plain value:

```jabr
let ages = {"Ada": 36}

fn age_text(name: str) -> str =
  match get(ages, name)
    none -> "unknown"
    age -> "{age} years"

print(age_text("Ada"), age_text("Bob"))
```

## Several values at once

Match on a tuple:

```jabr
fn fizz(n: int) -> str =
  match (n % 3, n % 5)
    (0, 0) -> "FizzBuzz"
    (0, _) -> "Fizz"
    (_, 0) -> "Buzz"
    _ -> str(n)

print(range(1, 16) | map fizz | join " ")
```

## Guards and coverage

An arm with an `if` may not apply, so it doesn't count towards covering a case. The checker wants an arm without a condition after it.
