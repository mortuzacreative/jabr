# Syntax summary

The whole syntax on one page.

## Definitions

```jabr check
# a constant and a variable at the top level
let rate = 1.25
var runs = 0

# types: record, sum type, type with a rule, second name
type Item = {name: str, price: float}
type Shape = Circle(r: float) | Rect(w: float, h: float) | Empty
type Pos = int where it > 0
type Names = [str]

# functions: one expression, a block, a contract, effects
fn double(x: int) -> int = x * 2

fn area(s: Shape) -> float =
  match s
    Circle(r) -> 3.14159 * r * r
    Rect(w, h) -> w * h
    Empty -> 0.0

fn share(total: int, n: Pos) -> int
  requires total >= 0
  ensures result <= total
  = div(total, n)

# for any type: `a` is whatever the caller uses, `n` is int or float
fn or_else(x: a?, other: a) -> a = unwrap_or(x, other)

fn save(path: str, items: [Item]) -> none ! IoErr uses fs, io
  let text = items | map (i -> "{i.name},{i.price * rate}") | join "\n"
  write_file(path, text)?
  print("saved {len(items)}")

# usable from other files
pub fn version() -> str = "1.0"

test "double"
  double(4) == 8

fn main() -> none uses io
  print(double(21))
```

## Expressions

| Written | Is |
|---|---|
| `f(a, b)`, `f(name: a)` | a call |
| `a.f`, `a.f(b)` | `f(a)`, `f(a, b)`, or a field |
| `a \| f`, `a \| f b c` | `f(a)`, `f(a, b, c)` |
| `x -> e`, `(a, b) -> e`, `() -> e` | a lambda |
| `.name`, `.0` | `x -> x.name`, `x -> x.0` |
| `[1, 2]`, `{"a": 1}`, `(1, "a")` | list, map, tuple |
| `xs[0]`, `xs[-1]`, `m["key"]`, `t.0` | an item |
| `r with a: 1, b: 2` | a changed copy of a record |
| `if c then a else b` | a choice |
| `x?` | the value, or return the error or `none` |
| `"text {e}"`, `r"raw"`, `"""long"""` | text |

## Statements

| Written | Does |
|---|---|
| `let x = e`, `let x: T = e`, `let (a, b) = e` | names a value |
| `var x = e` | makes a variable |
| `x = e`, `xs[0] = e`, `r.field = e`, `x += e` | changes a variable |
| `if c`, `else if c`, `else`, each with a block | chooses |
| `match e` with an indented arm for each case | chooses by shape |
| `for x in e`, `for (a, b) in e` with a block | repeats for each item |
| `while c` with a block | repeats while true |
| `break`, `continue` | leaves the loop, or goes on with its next round |
| `return e`, `return` | leaves the function |

## Types

`int`, `float`, `bool`, `str`, `none`, `[T]`, `{K: V}`, `(A, B)`, `T?`, `T ! E`, `A -> B`, `(A, B) -> C`, and the names of your own types.

## Keywords

`fn let var if then else match for in while break continue return type use pub requires ensures where test uses with and or not true false none`

These can't be used as names. `where` is also the name of a pipeline step.

## Layout

- A block is indented by two spaces more than the line that starts it. Tabs aren't allowed.
- A line that starts with `|` continues the pipeline above.
- Inside brackets, line breaks don't matter, and a comma may follow the last item.
- `#` starts a comment.
- A space before `(` matters in pipelines: `map (x -> x)` gives `map` an argument.
