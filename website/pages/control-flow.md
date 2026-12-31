# Conditions and loops

`if`, `for` and `while`.

## if

`if` gives a value, so there's no separate `? :` operator:

```jabr
let temp = 31
let word = if temp > 30 then "hot" else if temp > 15 then "fine" else "cold"
print(word)
```

With blocks, leave out `then`:

```jabr
let stock = 0
if stock == 0
  print("sold out")
  print("order more")
else if stock < 5
  print("almost gone")
else
  print("plenty")
```

The condition must be a `bool`. Write `len(xs) > 0`, not `xs`. Both branches need the same type when the value is used.

Without `else`, the value is `none` when the condition is false, so it's an [optional](errors.md#values-that-may-be-missing):

```jabr
let score = 95
let medal = if score > 90 then "gold"
print(unwrap_or(medal, "no medal"))
```

## for

```jabr
for name in ["Ada", "Bob"]
  print("hi {name}")

for i in range(3)
  print(i, i * i)

for (i, name) in ["Ada", "Bob"] | enumerate
  print(i, name)
```

`for` goes over a list, a map (as `(key, value)` pairs) or the characters of a string. The names on the left can take a tuple apart.

## while

```jabr
var n = 27
var steps = 0
while n != 1
  n = if n % 2 == 0 then div(n, 2) else 3 * n + 1
  steps += 1
print(steps)
```

## break and continue

`break` leaves the loop, and `continue` goes on with the next round:

```jabr
for line in ["# scores", "Ada 7", "", "Bob 9", "end", "Cy 3"]
  if line == "end" then break
  if line == "" or line.starts_with("#") then continue
  print(line)
```

- In a loop inside a loop, they act on the inner one. To leave both, put them in a function and `return`.
- They can stand where a value is expected, when there's no value to give:

```jabr
var total = 0
for text in ["4", "x", "5"]
  let n = if text.is_digits then int(text) else continue
  total += n
print(total)
```

- A lambda is a function of its own, so it can't leave the loop around it ([E0714](error-codes.md#e0714-break-or-continue-outside-a-loop)).

`return` leaves the function, and every loop in it:

```jabr
fn first_square_over(limit: int) -> int
  var i = 0
  while true
    i += 1
    if i * i > limit
      return i * i
  0

print(first_square_over(50))
```

## Loop or pipeline?

If a loop only builds a list or adds something up, a [pipeline](pipelines.md) is shorter and has nothing to get wrong. Use a loop when each round does something, such as printing, or when it depends on what earlier rounds changed.

## Blocks

Blocks are indented with two spaces. Tabs aren't allowed. Inside `( )`, `[ ]` and `{ }`, line breaks don't matter, so long calls and lists can be laid out freely. [`jabr fmt`](cli.md#jabr-fmt) puts any file in the standard layout.
