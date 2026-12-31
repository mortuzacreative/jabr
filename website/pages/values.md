# Values and variables

Numbers, text, booleans, the operators on them, and names that hold them.

## Names

```jabr
let limit = 10
var total = 0
total += limit
total *= 2
print(limit, total)
```

`let` makes a name that can't change, and `var` one that can. Use `let` unless you need to change it. The assignment operators are `=`, `+=`, `-=`, `*=` and `/=`.

```jabr error E0604
let limit = 10
limit = 20
```

A name can't be defined twice in the same block. An inner block can use the same name again for a new variable:

```jabr
let x = 1
if true
  let x = 2
  print("inside", x)
print("outside", x)
```

A type can be written after the name. You rarely need to, except to ask for a [type with a rule](types.md#types-with-a-rule) or to give an empty list its item type:

```jabr
let names: [str] = []
let ratio: float = 2
print(names, ratio)
```

### Naming rules

Names of values and functions start with a lowercase letter, and names of types and variants with a capital. The usual style is `snake_case` and `PascalCase`.

## Values are independent

`let b = a` behaves like a copy, for every type. Changing one never changes the other, so a function can't change a list you passed to it.

```jabr
var xs = [1, 2]
let before = xs
xs[0] = 9
xs += [3]
print(xs, before)
```

This doesn't cost a copy each time: the data is shared until someone changes it.

## Numbers

| Type | What it holds | Written |
|---|---|---|
| `int` | whole numbers, 64 bits | `42`, `-7`, `1_000_000`, `0xff` |
| `float` | decimal numbers, 64 bits | `3.14`, `2.0`, `1e-7` |

```jabr
print(7 + 2, 7 - 2, 7 * 2, 7 / 2, 7 % 2)
print(div(7, 2), div(-7, 2), -7 % 2)
print(1 + 2.5, 0.1 + 0.2, 1e20)
```

- `/` always gives a `float`, even when both sides are whole. Use `div(a, b)` for whole numbers.
- `div` rounds down, and `%` has the sign of the right side, as in Python.
- An `int` is accepted where a `float` is expected. No other type converts by itself.
- To get an `int` from a `float`, choose how: `int` cuts off the fraction, and `round`, `floor` and `ceil` do what they say.

A result that doesn't fit in 64 bits stops the program instead of giving a wrong number:

```jabr error E0703
let big = 9223372036854775807
print(big + 1)
```

## Text

```jabr
let who = "Ada"
print("Hello {who}, that's {len(who)} letters and {1 + 1} is two")
print("a quote \" a brace \{ a tab\tend")
print(r"raw: \n and {who} stay as they are")
print("""several
lines""")
```

| Written | Means |
|---|---|
| `"..."` | text; `{expression}` is replaced by its value |
| `r"..."` | raw text: no escapes and no `{...}` |
| `"""..."""` | text over several lines |
| `\n`, `\t`, `\r`, `\0` | new line, tab, carriage return, zero character |
| `\"`, `\\`, `\{`, `\}` | the character itself |

Text is Unicode. Its length and positions count characters, not bytes:

```jabr
let s = "héllo 😀"
print(len(s), s[1], s[-1], s.upper, s | reverse)
```

`+` joins two strings, but doesn't convert: `"n: " + 3` is an error. Write `"n: {3}"`. The [string functions](stdlib.md#text) include `split`, `join`, `trim`, `replace` and more.

## Booleans

`true` and `false`, combined with the words `and`, `or` and `not`. `and` and `or` skip the right side when the left side decides.

```jabr
let age = 30
print(age > 18 and age < 65, not true or false)
```

Conditions must be real booleans. There's no "truthiness", so an empty list or `0` isn't false:

```jabr error E0407
let xs = [1, 2]
if xs
  print("not empty")
```

## Comparing

`==` and `!=` compare by content, for every type: lists, records and maps too. `<`, `<=`, `>` and `>=` work on numbers, on text, and on tuples item by item.

```jabr
print([1, 2] == [1, 2], (2, "a") < (2, "b"), "apple" < "pear")
```

Comparing different types is a mistake, not `false`, and comparisons can't be chained:

```jabr error E0402
print(1 == "1")
```

```jabr error E0201
print(1 < 2 < 3)
```

`x in xs` checks a list, a map's keys, or part of a string:

```jabr
print(2 in [1, 2], "a" in {"a": 1}, "ell" in "hello")
```

## Comments

A comment starts with `#` and goes to the end of the line.

## Order of operations

From tightest to loosest:

| Operators | |
|---|---|
| `f(x)`, `xs[i]`, `x.name`, `x?` | calls, items, fields, passing errors up |
| `-x` | minus sign |
| `*`, `/`, `%` | |
| `+`, `-` | |
| `\|` | pipeline steps |
| `==`, `!=`, `<`, `<=`, `>`, `>=`, `in` | comparisons |
| `not` | |
| `and` | |
| `or` | |

Everything is evaluated in the order it's written, from left to right.
