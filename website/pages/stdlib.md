# Standard library

Every built-in function, with its types and an example you can run.

These functions need no `use`. Each can be called in three ways: `lower(s)`, `s.lower` or `s | lower`.

In the types below, `a`, `b`, `k` and `v` stand for any type, and `n` for `int` or `float`. `a?` is an [optional](errors.md#values-that-may-be-missing), and `a ! e` a [result](errors.md#operations-that-may-fail). Where a function has several lines, it accepts any of those forms.

## Lists

These take a list first, so they work as [pipeline](pipelines.md) steps. None of them changes the list it's given.

### `map`

A new list with the function applied to each item.

```jabr
print([1, 2, 3] | map (x -> x * 10))
print(["a", "b"] | map .upper)
```

### `where`

The items for which the function gives `true`.

```jabr
print([5, 12, 8] | where (x -> x > 6))
```

### `reduce`

Combines the items into one value. It starts with the second argument, and calls the function with the value so far and each item.

```jabr
print([1, 2, 3, 4] | reduce 1 ((product, x) -> product * x))
```

### `sort`

The items in order, smallest first. Works on numbers, text and tuples.

```jabr
print([3, 1, 2] | sort, ["pear", "fig"] | sort)
```

### `sort_desc`

The items in order, largest first.

```jabr
print([3, 1, 2] | sort_desc)
```

### `sort_by`

The items, ordered by what the function gives for each. Items that tie keep their order.

```jabr
print(["pear", "fig", "apple"] | sort_by .len)
```

### `sort_desc_by`

Like `sort_by`, largest first. Items that tie keep their order.

```jabr
print([("a", 1), ("b", 3), ("c", 2)] | sort_desc_by .1)
```

### `take`

The first items, up to the given number.

```jabr
print([1, 2, 3, 4] | take 2, [1] | take 5)
```

### `skip`

Everything after the first items.

```jabr
print([1, 2, 3, 4] | skip 3)
```

### `first`

The first item, or `none` if the list is empty.

```jabr
print(first([7, 8]))
```

### `last`

The last item, or `none` if the list is empty.

```jabr
print(last([7, 8]))
```

### `find`

The first item for which the function gives `true`, or `none`.

```jabr
print([5, 12, 8] | find (x -> x > 6))
print([5, 12, 8] | find (x -> x > 50))
```

### `any`

Whether the function gives `true` for at least one item. `false` for an empty list.

```jabr
print([1, 2] | any (x -> x > 1))
```

### `all`

Whether the function gives `true` for every item. `true` for an empty list.

```jabr
print([1, 2] | all (x -> x > 1))
```

### `count`

How many items there are, or how many the function gives `true` for.

```jabr
print([4, 7, 9] | count, [4, 7, 9] | count (x -> x % 2 == 1))
```

### `sum`

The items added up. 0 for an empty list.

```jabr
print([1, 2, 3] | sum, [0.5, 1.5] | sum)
```

### `min`

The smallest item, or the smaller of two numbers. An empty list is an error.

```jabr
print([3, 1, 2] | min, min(4, 9))
```

### `max`

The largest item, or the larger of two numbers. An empty list is an error.

```jabr
print([3, 1, 2] | max, max(4, 9))
```

### `group_by`

A map from what the function gives to the list of items that gave it, in the order first seen.

```jabr
print(["ant", "bee", "ape"] | group_by (w -> w[0]))
```

### `count_by`

A map from each item to how often it occurs, or from what the function gives to how many items gave it.

```jabr
print("to be or not to be".split | count_by)
print([1, 2, 3, 4, 5] | count_by (x -> x % 2 == 0))
```

### `unique`

The items without repeats, in the order first seen.

```jabr
print([3, 1, 3, 2, 1] | unique)
```

### `reverse`

The list, or a string, backwards.

```jabr
print([1, 2, 3] | reverse, "abc" | reverse)
```

### `zip`

Pairs of items from two lists. Stops at the end of the shorter one.

```jabr
print(zip(["a", "b", "c"], [1, 2]))
```

### `enumerate`

Pairs of position and item, counting from 0.

```jabr
print(["a", "b"] | enumerate)
```

### `flat`

One list from a list of lists.

```jabr
print([[1, 2], [], [3]] | flat)
```

### `somes`

The values of a list of optionals, without the `none`s.

```jabr
let answers: [int?] = [1, none, 3]
print(answers | somes)

fn number(t: str) -> int? = if t.is_digits then int(t) else none

print(["12", "x", "7"] | map number | somes)
```

### `range`

Whole numbers: up to an end, from a start to an end, or with a step. The end isn't included.

```jabr
print(range(4), range(2, 5), range(10, 0, -4))
```

## Lists, maps and text

These work on more than one kind of value.

### `len`

How many items a list or map has, or how many characters a string has.

```jabr
print(len([1, 2]), len({"a": 1}), len("héllo"))
```

### `is_empty`

Whether there's nothing in it.

```jabr
print([1] | is_empty, "".is_empty)
```

### `contains`

Whether a list has an item, a map has a key, or a string has a part. The same as `x in xs`.

```jabr
print([1, 2].contains(2), {"a": 1}.contains("b"), "hello".contains("ell"))
```

### `get`

The item at a position or key, or `none` if there isn't one. Negative positions count from the end.

```jabr
print(get([1, 2], 0), get([1, 2], 5), get({"a": 1}, "b"), get("abc", -1))
```

## Maps

Maps keep the order in which keys were first added.

### `keys`

The keys, as a list.

```jabr
print({"a": 1, "b": 2}.keys)
```

### `values`

The values, as a list.

```jabr
print({"a": 1, "b": 2}.values)
```

### `items`

The pairs of key and value, as a list of tuples.

```jabr
print({"a": 1, "b": 2}.items)
```

### `to_map`

A map from a list of pairs. If a key is repeated, its last value counts.

```jabr
print([("a", 1), ("b", 2), ("a", 9)] | to_map)
```

### `put`

A copy of the map with a key added or changed.

```jabr
print({"a": 1} | put "b" 2)
```

### `remove`

A copy of the map without a key. Nothing happens if it isn't there.

```jabr
print({"a": 1, "b": 2} | remove "a")
```

## Text

Positions and lengths count characters, not bytes.

### `split`

The parts between separators. Without a separator, the words: any spaces and line ends separate them.

```jabr
print("a,b,,c".split(","), "  two  words ".split)
```

### `join`

One string from a list of strings, with a separator between them if you give one.

```jabr
print(["a", "b"] | join ", ", ["a", "b"] | join)
print([1, 2] | map str | join "-")
```

### `lines`

The lines of a text, without the line ends.

```jabr
print("one\ntwo".lines)
```

### `chars`

The characters, as a list of strings.

```jabr
print("abc".chars)
```

### `lower`

In lowercase.

```jabr
print("Hello".lower)
```

### `upper`

In uppercase.

```jabr
print("Hello".upper)
```

### `trim`

Without the spaces and line ends at both ends.

```jabr
print("[" + "  hi ".trim + "]")
```

### `replace`

With every occurrence of one string replaced by another.

```jabr
print("a-b-c".replace("-", "+"))
```

### `starts_with`

Whether the text starts with a string.

```jabr
print("jabr.toml".starts_with("jabr"))
```

### `ends_with`

Whether the text ends with a string.

```jabr
print("jabr.toml".ends_with(".toml"))
```

### `is_digits`

Whether it's one or more digits 0 to 9, and nothing else. Check this before `int(text)`.

```jabr
print("42".is_digits, "-4".is_digits, "".is_digits)
```

### `is_letters`

Whether it's one or more letters, of any alphabet, and nothing else.

```jabr
print("héllo".is_letters, "a1".is_letters)
```

## Numbers

`+`, `-`, `*`, `/` and `%` are [operators](values.md#numbers).

### `div`

Whole-number division, rounded down. Dividing by 0 is an error.

```jabr
print(div(7, 2), div(-7, 2))
```

### `abs`

Without the sign.

```jabr
print(abs(-3), abs(2.5))
```

### `round`

The nearest whole number, or rounded to a number of decimals. A value exactly halfway goes to the even neighbour.

```jabr
print(round(2.6), round(3.14159, 2), round(2.5), round(3.5))
```

### `floor`

Rounded down to a whole number.

```jabr
print(floor(2.7), floor(-2.1))
```

### `ceil`

Rounded up to a whole number.

```jabr
print(ceil(2.1), ceil(-2.7))
```

### `sqrt`

The square root. A negative number is an error.

```jabr
print(sqrt(16), sqrt(2.0))
```

### `pow`

The first number to the power of the second. Whole numbers give a whole number, so the exponent can't be negative then. For a fraction, use a float.

```jabr
print(pow(2, 10), pow(2.0, 0.5), pow(2.0, -1))
```

## Converting


### `str`

Any value as text, as `print` would show it.

```jabr
print(str(42) + "!", str([1, 2]))
```

### `int`

A whole number from text or a float. The fraction of a float is cut off. Text that isn't a whole number is an error.

```jabr
print(int("42") + 1, int(2.9), int(-2.9))
```

### `float`

A float from text or a whole number.

```jabr
print(float("2.5") * 2, float(3))
```

### `type_of`

The name of a value's type, as text.

```jabr
print(type_of(1), type_of("a"), type_of([1]))
```

## Results and optionals

See [Missing values and errors](errors.md).

### `Ok`

A success, for a function that returns `T ! E`. Returning the plain value does the same.

```jabr
fn half(n: int) -> int ! str =
  if n % 2 == 0 then Ok(div(n, 2)) else Err("{n} is odd")

print(half(8))
```

### `Err`

An error, for a function that returns `T ! E`.

```jabr
fn half(n: int) -> int ! str =
  if n % 2 == 0 then Ok(div(n, 2)) else Err("{n} is odd")

print(half(7))
```

### `unwrap_or`

The value inside, or the second argument if there's an error or `none`.

```jabr
print(unwrap_or(first([5]), 0), get({"a": 1}, "b") | unwrap_or 0)
```

### `unwrap`

The value inside. An error or `none` stops the program, so use it only when you're sure.

```jabr
print(unwrap(first([5])))
```

### `assert`

Stops the program if the condition is false, with the message if you give one.

```jabr
assert(1 + 1 == 2, "arithmetic is broken")
print("still running")
```

### `panic`

Stops the program with a message.

```jabr error E0710
panic("this should never happen")
```

## Screen, keyboard and system

These need `uses io` in the function that calls them. Top-level code can call them freely.

### `print`

Writes its arguments with spaces between them, then a new line. Takes any number of values of any type.

```jabr
print("total:", 3, [1, 2], none)
```

### `read_line`

One line typed by the user, without the line end, or `none` at the end of the input.

```jabr
print("What's your name?")
match read_line()
  none -> print("no answer")
  name -> print("hello {name}")
```

### `args`

The arguments after the program's name.

```jabr
match args()
  [name] -> print("hello {name}")
  _ -> print("usage: jabr run hello.jabr NAME")
```

### `env`

An environment variable, or `none` if it isn't set.

```jabr
print(unwrap_or(env("NO_SUCH_VARIABLE"), "not set"))
```

### `now`

Seconds since the start of 1970, as a float.

```jabr
let start = now()
print(now() - start < 5.0)
```

### `random`

A random float from 0 up to, but not including, 1. The numbers differ each time, and aren't meant for passwords or keys.

```jabr
let dice = floor(random() * 6) + 1
print(dice >= 1 and dice <= 6)
```

## Files

These need `uses fs`. Text is read and written as UTF-8. When something goes wrong, the error is an `IoErr`: `NotFound(path)`, `Denied(path)` or `IoFailed(msg)`.

### `read_file`

The whole text of a file.

```jabr
match read_file("missing.txt")
  Ok(text) -> print(text)
  Err(NotFound(path)) -> print("there's no {path}")
  Err(e) -> print("can't read it: {e}")
```

### `write_file`

Writes a file, replacing what was there.

```jabr
print(write_file("note.txt", "hello\n"))
print(read_file("note.txt"))
```

### `append_file`

Adds text to the end of a file, and makes the file if there is none.

```jabr
write_file("log.txt", "one\n")
append_file("log.txt", "two\n")
print(unwrap(read_file("log.txt")).lines)
```

### `file_exists`

Whether there's a file or folder with this name.

```jabr
print(file_exists("missing.txt"))
```

### `list_dir`

The names in a folder, sorted.

```jabr
write_file("b.txt", "")
write_file("a.txt", "")
print(unwrap(list_dir(".")) | where .ends_with(".txt"))
```

## JSON

A JSON value has the type `Json`, which is a sum type: `JNull`, `JBool(value)`, `JNum(value)`, `JStr(value)`, `JList(items)` and `JObj(fields)`. Take it apart with [`match`](matching.md). Numbers are floats, and objects keep the order of their keys.

### `parse_json`

A `Json` value from text. The error is `BadJson(msg, pos)`, where `pos` is the position of the problem.

```jabr
print(parse_json("[1, true, null]"))
print(parse_json("[1, 2"))
```

### `to_json`

The text of a `Json` value, without extra spaces.

```jabr
print(to_json(JObj({"name": JStr("Ada"), "tags": JList([JNum(1.0), JNull])})))
```

### `json_get`

A field of an object, or `JNull` if it isn't there or the value isn't an object.

```jabr
type User = {name: str, age: int}

fn to_user(j: Json) -> User? =
  match (json_get(j, "name"), json_get(j, "age"))
    (JStr(name), JNum(age)) -> User(name, int(age))
    _ -> none

let j = unwrap(parse_json(r"""{"name": "Ada", "age": 36}"""))
print(to_user(j), to_user(JNull))
```

## HTTP

These need `uses net`. The error is an `HttpErr`: `HttpStatus(code, body)` when the server answers with 400 or above, and `HttpFailed(msg)` when there's no answer.

### `http_get`

The body of a web address, as text.

```jabr check
fn show(url: str) -> none uses net, io =
  match http_get(url)
    Ok(body) -> print("{len(body)} characters")
    Err(HttpStatus(code, _)) -> print("the server said {code}")
    Err(HttpFailed(msg)) -> print("no answer: {msg}")

fn main() -> none uses net, io
  show("https://example.com")
```

### `http_post`

Sends text to a web address as JSON (`application/json`), and gives the body of the answer.

```jabr check
fn send(url: str, name: str) -> str ! HttpErr uses net =
  http_post(url, to_json(JObj({"name": JStr(name)})))
```
