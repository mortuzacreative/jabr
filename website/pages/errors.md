# Missing values and errors

No null and no exceptions: a type tells you when something may be missing or may fail.

## Values that may be missing

`T?` is a `T` or `none`. Looking something up gives one:

```jabr
let ages = {"Ada": 36}
let ada = get(ages, "Ada")
let bob = get(ages, "Bob")
print(ada, bob)
print(unwrap_or(ada, 0) + unwrap_or(bob, 0))
```

You can't use it as a plain value until you've said what happens when it's `none`:

```jabr error E0403
let ages = {"Ada": 36}
print(get(ages, "Ada") + 1)
```

| To | Write |
|---|---|
| Use a default | `unwrap_or(x, 0)` |
| Do different things | `match x` with a `none` arm |
| Pass the `none` up to the caller | `x?` |
| Test for it | `x == none`, `x != none` |
| Stop the program if it's missing | `unwrap(x)` |
| Drop the `none`s from a list | `xs \| somes` |

A list that mixes values and `none` needs its type written: `let xs: [int?] = [1, none, 3]`.

A plain value fits where a `T?` is expected: `return 5` is fine in a function that returns `int?`. An optional of an optional is just an optional.

## Operations that may fail

`T ! E` is a success holding a `T`, or an error holding an `E`. Describe the errors with a [sum type](types.md#sum-types), so each carries what its handler needs:

```jabr
type ConfigErr = Missing(key: str) | Bad(key: str, value: str)

fn parse_port(text: str) -> int ! ConfigErr =
  if text == "" then Missing("port")
  else if text.is_digits then int(text)
  else Bad("port", text)

for t in ["8080", "", "80x"]
  match parse_port(t)
    Ok(p) -> print("port {p}")
    Err(Missing(key)) -> print("{key} is missing")
    Err(Bad(key, value)) -> print("{key} can't be '{value}'")
```

In a function that returns `T ! E`, returning an `E` makes an error, and anything else is a success. You can write `Ok(x)` and `Err(e)` yourself when that's clearer, or when `T` and `E` are the same type.

`unwrap_or(parse_port(t), 80)` uses a default instead.

## Passing errors up

`?` after a value means: if it's an error, return that error from this function now. Otherwise, go on with the value inside.

```jabr
type ParseErr = NotANumber(text: str)

fn number(text: str) -> int ! ParseErr =
  if text.is_digits then int(text) else NotANumber(text)

fn add(a: str, b: str) -> int ! ParseErr =
  number(a)? + number(b)?

print(add("1", "2"), add("1", "x"))
```

You can see every place a function may leave early, because each has a `?`. It works on optionals too, in a function that returns one:

```jabr
type User = {name: str, boss: str?}

let users = {"Ada": User("Ada", "Bob"), "Bob": User("Bob", none)}

fn boss_of_boss(name: str) -> str? =
  get(users, get(users, get(users, name)?.boss?)?.boss?)?.name

print(boss_of_boss("Ada"))
```

The caller's error type must match, or it's a mistake found before running:

```jabr error E0702
fn size(path: str) -> int uses fs =
  len(read_file(path)?)
```

## Different error types

When one function calls others with different errors, make a type that covers them, and convert at the edge:

```jabr
type AppErr = CantRead(path: str) | BadPort(text: str)

fn port_from(path: str) -> int ! AppErr uses fs =
  match read_file(path)
    Err(_) -> CantRead(path)
    Ok(text) if text.trim.is_digits -> int(text.trim)
    Ok(text) -> BadPort(text)

print(port_from("no-such-file.txt"))
```

## When to stop the program

Some things aren't expected failures but mistakes in the program. For those:

- `assert(condition, "message")` stops with the message if the condition is false.
- `panic("message")` always stops.
- `unwrap(x)` stops if there's no value.
- [Contracts](contracts.md) stop when a rule is broken.

```jabr error E0706
fn average(xs: [float]) -> float
  assert(len(xs) > 0, "average needs at least one number")
  sum(xs) / len(xs)

print(average([]))
```

Nothing can catch these. If the caller should be able to recover, return `T ! E`.
