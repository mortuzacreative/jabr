# Pipelines

Work on data in steps that read from left to right.

## The idea

`x | f a` means `f(x, a)`. The value on the left becomes the first argument.

```jabr
type Order = {id: int, customer: str, total: float, paid: bool}

let orders = [
  Order(1, "Ada", 40.0, true),
  Order(2, "Bob", 15.5, false),
  Order(3, "Ada", 99.0, false),
]

let owed = orders | where not .paid | map .total | sum
print("still owed: {owed}")
```

Read it as: orders, the ones not paid, their totals, added up. Long pipelines go over several lines, each starting with `|`:

```jabr
let text = "the cat and the hat and the bat"
let top = text.split
  | count_by
  | items
  | sort_desc_by .1
  | take 2
print(top)
```

## Arguments to a step

Arguments after a step's name are separated by spaces. Put a lambda in parentheses.

```jabr
let xs = [3, 1, 2]
print(xs | map (x -> x * 2) | join_all)
print(xs | reduce 100 ((acc, x) -> acc - x))

fn join_all(xs: [int]) -> str = xs | map str | join ", "
```

Any function can be a step, including your own and variants of a sum type. The space before `(` matters: `map (x -> x)` gives `map` an argument, while `f(x)` is a call.

## Field shorthand

`.name` stands for `x -> x.name`, and can go on: `.email.lower`. `not .paid` works too. For tuples, use `.0` and `.1`.

## The steps

| To | Use |
|---|---|
| Change every item | [`map`](stdlib.md#map) |
| Keep some items | [`where`](stdlib.md#where), [`take`](stdlib.md#take), [`skip`](stdlib.md#skip), [`unique`](stdlib.md#unique), [`somes`](stdlib.md#somes) |
| Put in order | [`sort`](stdlib.md#sort), [`sort_desc`](stdlib.md#sort-desc), [`sort_by`](stdlib.md#sort-by), [`sort_desc_by`](stdlib.md#sort-desc-by), [`reverse`](stdlib.md#reverse) |
| Get one item | [`first`](stdlib.md#first), [`last`](stdlib.md#last), [`find`](stdlib.md#find), [`min`](stdlib.md#min), [`max`](stdlib.md#max) |
| Boil down to one value | [`sum`](stdlib.md#sum), [`count`](stdlib.md#count), [`join`](stdlib.md#join), [`reduce`](stdlib.md#reduce) |
| Answer yes or no | [`any`](stdlib.md#any), [`all`](stdlib.md#all), [`contains`](stdlib.md#contains) |
| Group | [`group_by`](stdlib.md#group-by), [`count_by`](stdlib.md#count-by) |
| Combine | [`zip`](stdlib.md#zip), [`enumerate`](stdlib.md#enumerate), [`flat`](stdlib.md#flat) |

## Recipes

```jabr
type Sale = {city: str, amount: int}

let sales = [Sale("Oslo", 5), Sale("Rome", 9), Sale("Oslo", 7), Sale("Lima", 2)]

# total for each city, largest first
let totals = sales
  | group_by .city
  | items
  | map ((city, list) -> (city, list | map .amount | sum))
  | sort_desc_by .1
print(totals)

# number the lines
for (i, s) in sales | enumerate
  print("{i + 1}. {s.city}")

# the best sale, if there is one
print(sales | sort_desc_by .amount | first)

# all pairs
print([1, 2] | map (a -> ["x", "y"] | map (b -> "{a}{b}")) | flat)
```

## How it runs

Pipelines compile to plain loops, with the lambdas put in place. `range(...)` at the start of a pipeline counts without building a list. Writing `xs | where f | map g` costs about what the hand-written loop would.

A pipeline binds tighter than a comparison, so `xs | count > 0` means `(xs | count) > 0`.
