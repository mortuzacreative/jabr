# Functions

Short functions, longer ones, functions as values, and the two ways to call them.

## Defining one

```jabr
fn square(x: int) -> int = x * x

fn grade(score: int) -> str
  if score >= 90
    return "A"
  let passed = score >= 60
  if passed then "B" else "C"

print(square(7), grade(95), grade(70), grade(10))
```

- **One expression:** write `=` and the expression. It can start on the next line, indented.
- **Several steps:** leave out the `=` and indent the body. The last line is the result.
- `return` leaves early. You don't need it on the last line.

Every parameter and result has a type. That's the part a reader (or an AI) relies on, so it's always written. A function that gives nothing back returns `none`. You may leave out `-> none`; leaving out any other result type is an error.

```jabr
fn greet(name: str) -> none uses io =
  print("hi {name}")

greet("Ada")
```

`uses io` is there because it prints. See [Effects](effects.md).

The order of functions in a file doesn't matter, and they can call each other and themselves.

## Calling

```jabr
type User = {name: str, email: str, active: bool}

fn area(width: float, height: float) -> float = width * height

print(area(2.0, 3.0), area(height: 3.0, width: 2.0))
print(User(name: "Ada", email: "a@x.com", active: true))
```

Arguments go by position or by name. Names help when several arguments have the same type.

## Default values

A parameter can have a default value, for calls that leave it out.

```jabr
fn greet(name: str, greeting: str = "Hello", times: int = 1) -> str =
  range(times) | map (i -> "{greeting}, {name}!") | join(" ")

print(greet("Rina"))
print(greet("Rina", "Hi"))
print(greet("Rina", times: 2))
```

The default is any expression. It's worked out at each call that needs it, and can use the parameters before it:

```jabr
fn area(width: int, height: int = width) -> int = width * height

print(area(3), area(3, 5))
```

- Parameters with a default come after those without.
- A default belongs to the function: if it reads a file or the clock, the function needs [`uses`](effects.md).
- A function used as a value takes all its arguments. To leave some out there, write a lambda: `names | map (n -> greet(n))`.

## Calling with a dot

`x.f` calls any function `f` with `x` as its first argument, unless `x` is a record with a field `f`.

```jabr
fn shout(s: str) -> str = s.upper + "!"

print("hello".shout, shout("hello"))
print("a,b,c".split(","), " x ".trim.upper)
```

There are no methods and no classes. This one rule replaces them, and works for your own functions as well as the built-in ones.

## Lambdas

A lambda is a function without a name.

```jabr
print([1, 2, 3] | map (x -> x * 10))
print([1, 2, 3] | reduce 0 ((sum, x) -> sum + x))
let now_or_later = () -> "later"
print(now_or_later())
```

| Written | Means |
|---|---|
| `x -> x * 2` | one parameter |
| `(a, b) -> a + b` | several parameters |
| `() -> 5` | none |
| `.email` | `x -> x.email` |
| `.email.lower` | `x -> x.email.lower` |
| `.1` | `x -> x.1`, the second item of a tuple |

When a function that takes one argument is expected, a lambda with several parameters takes a tuple apart:

```jabr
let ages = {"Ada": 36, "Bob": 41}
print(ages.items | map ((name, age) -> "{name} is {age}"))
```

## Functions as values

Functions can be passed, returned, and kept in lists and records. `A -> B` is the type of a function; with several parameters it's `(A, B) -> C`.

```jabr
fn adder(n: int) -> (int -> int) = x -> x + n

fn twice(f: int -> int, x: int) -> int = f(f(x))

let steps = [adder(1), adder(10), x -> x * x]
print(steps | map (f -> f(5)), twice(adder(3), 10))
```

A lambda shares the variables around it. It sees later changes to a `var`, and can change it:

```jabr
var count = 0
let tick: int -> int = by -> count + by
count = 40
print(tick(2))
```

## Functions for any type

A lowercase letter in a parameter's type stands for any type. The same letter means the same type everywhere in the function:

```jabr
fn first_or(xs: [a], fallback: a) -> a =
  match xs
    [] -> fallback
    [x, ..] -> x

print(first_or([3, 4], 0), first_or([], "none yet"))
```

Different letters can be different types. Take a function where the work depends on the type:

```jabr
type User = {name: str, age: int}

fn index_by(xs: [v], key: v -> k) -> {k: v}
  var out = {}
  for x in xs
    out[key(x)] = x
  out

let users = [User("Ada", 36), User("Bob", 41)]
let by_name = users | index_by .name
print(by_name["Bob"].age)
```

The letter `n` stands for `int` or `float` only, so it can be used in sums and comparisons:

```jabr
fn clamp(x: n, low: n, high: n) -> n
  requires low <= high
  if x < low then low else if x > high then high else x

print(clamp(12, 0, 10), clamp(0.25, 0.5, 1.0))
```

Inside the function, a value of type `a` can be passed on, stored, printed and compared with `==`. Anything that only some types allow is an error, before the program runs:

```jabr error E0402
fn bigger(x: a, y: a) -> a = if x > y then x else y
```

- A letter in the result, or in a `let` inside the function, must also be in a parameter.
- To start a sum, write the type: `var total: n = 0`.
- Only functions can have type letters, not records and sum types.
- Compiled code has a separate copy of the function for each type it's used with, so it's as fast as one written for that type.
- `jabr test` tests the contracts of such a function with ints.

## Recursion

```jabr
fn gcd(a: int, b: int) -> int = if b == 0 then a else gcd(b, a % b)

print(gcd(1071, 462))
```

Recursion that never ends stops with an error ([E0711](error-codes.md#e0711-stack-overflow)) instead of crashing. The limit is 3,000 nested calls in the interpreter and 100,000 in native code.

## What runs first

`jabr run` runs the file's top-level code from top to bottom, and then `main()`, if there is one. A small script needs no `main`. In a larger program, put the work in `main` and keep the top level for constants.

```jabr
let greeting = "Hello"

fn main() -> none uses io
  print("{greeting} from main")

print("top-level code comes first")
```
