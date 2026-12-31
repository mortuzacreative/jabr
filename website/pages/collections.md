# Lists, maps and tuples

The three ways to hold several values, and how to read and change them.

## Lists

```jabr
let xs = [10, 20, 30, 40]
print(xs[0], xs[-1], len(xs), xs + [50], 20 in xs)
print(xs | take 2, xs | skip 2, xs | reverse)
```

Positions start at 0. A negative one counts from the end, so `xs[-1]` is the last item. A position outside the list is an error:

```jabr error E0708
let xs = [10, 20, 30]
print(xs[3])
```

If it may be missing, ask with `get`, which gives an [optional](errors.md#values-that-may-be-missing):

```jabr
let xs = [10, 20, 30]
print(get(xs, 1), get(xs, 9), unwrap_or(get(xs, 9), 0), first(xs))
```

### Changing a list

Lists in a `var` can be changed in place:

```jabr
var xs = [1, 2, 3]
xs[0] = 100
xs[1] += 5
xs += [4]
print(xs)
```

To change part of an item (a field of a record in the list, or a list in a list), build the new item and put that in: `xs[0] = xs[0] with done: true`. Often a [pipeline](pipelines.md) that makes a new list is clearer.

### Ranges

`range(n)` counts from 0 up to, but not including, `n`:

```jabr
print(range(5), range(2, 5), range(10, 0, -3))
```

## Maps

A map goes from keys to values. It keeps the order in which keys were first added.

```jabr
let ages = {"Ada": 36, "Bob": 41}
print(ages["Ada"], len(ages), "Cy" in ages)
print(ages.keys, ages.values, ages.items)
print(get(ages, "Cy"), unwrap_or(get(ages, "Cy"), 0))
```

`ages["Cy"]` would stop the program, because the key isn't there. `get` gives `none` instead.

```jabr
var stock = {"pen": 3}
stock["ink"] = 5
stock["pen"] += 1
print(stock)
print(put(stock, "pad", 9), remove(stock, "pen"), stock)
```

`put` and `remove` return a changed copy, so they also work on a `let`. An empty map is `{}`.

Go through a map as pairs:

```jabr
for (name, age) in {"Ada": 36, "Bob": 41}
  print("{name} is {age}")

let pairs = [("a", 1), ("b", 2)]
print(to_map(pairs), {"a": 1, "b": 2}.items | sort_desc_by .1 | to_map)
```

### What can be a key

Numbers, text, booleans, records, sum types, and tuples of those. A list or a map can't be a key, or be inside a tuple that is one:

```jabr error E0412
let seen = {[1, 2]: true}
```

Use a tuple instead: `{(1, 2): true}`.

## Tuples

A tuple is a fixed number of values that can have different types.

```jabr
let point = (3, "three", true)
print(point.0, point.1, point)
let (n, word, ok) = point
print(n, word, ok)
```

`.0` is the first item. `let` and `for` can take a tuple apart into names. Tuples are handy for returning two things at once. If the values need names to be understood, use a [record](types.md#records).

## Empty lists and maps

`[]` gets its item type from how it's used. If nothing says what it is, write it: `let xs: [int] = []`.
