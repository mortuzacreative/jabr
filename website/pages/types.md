# Types

Records, sum types, types with a rule, and how inference works.

## All the types

| Type | Meaning |
|---|---|
| `int`, `float`, `bool`, `str` | [simple values](values.md) |
| `[T]` | [list](collections.md) of `T` |
| `{K: V}` | [map](collections.md#maps) from `K` to `V` |
| `(A, B)` | [tuple](collections.md#tuples) |
| `T?` | [a `T`, or `none`](errors.md#values-that-may-be-missing) |
| `T ! E` | [a `T`, or an error `E`](errors.md#operations-that-may-fail) |
| `A -> B` | [function](functions.md#functions-as-values) |
| `none` | nothing; what a function returns when it has no result |
| `User`, `Shape`... | records and sum types you define |
| `a`, `b`, `n`... | in a function's signature, [any type](functions.md#functions-for-any-type); `n` is any number |

`bytes` is reserved for later. `any` turns checks off for a value; native code can't compile it, so avoid it.

## Records

A record groups named values.

```jabr
type User = {name: str, email: str, active: bool}

let ada = User("Ada", "ada@x.com", true)
let bob = User(name: "Bob", email: "bob@x.com", active: false)
print(ada.name, bob.active)
print(ada with active: false, email: "new@x.com")
print(ada)
```

`with` makes a copy with some fields changed; the original stays as it was. If the record is in a `var`, you can also set a field directly:

```jabr
type Point = {x: int, y: int}

var p = Point(1, 2)
p.x = 5
print(p, p == Point(5, 2))
```

Two records are equal when all their fields are.

## Sum types

A value of a sum type is exactly one of its variants. Each variant can carry its own fields.

```jabr
type Shape =
  Circle(r: float)
  Rect(w: float, h: float)

type Level = Low | Medium | High

fn area(s: Shape) -> float =
  match s
    Circle(r) -> 3.14159 * r * r
    Rect(w, h) -> w * h

print([Circle(1.0), Rect(2.0, 3.0)] | map area, High)
```

Write the variants on one line with `|`, or one to a line. Use a sum type wherever you'd otherwise have a string with a few allowed values, or a record where some fields only sometimes make sense. [`match`](matching.md) then makes sure you handle each one.

A type can contain itself:

```jabr
type Tree = Leaf | Node(left: Tree, value: int, right: Tree)

fn insert(t: Tree, v: int) -> Tree =
  match t
    Leaf -> Node(Leaf, v, Leaf)
    Node(l, x, r) if v < x -> Node(insert(l, v), x, r)
    Node(l, x, r) -> Node(l, x, insert(r, v))

fn to_list(t: Tree) -> [int] =
  match t
    Leaf -> []
    Node(l, x, r) -> to_list(l) + [x] + to_list(r)

print([5, 2, 8, 1] | reduce Leaf insert | to_list)
```

## Types with a rule

`where` adds a rule to a type. `it` is the value.

```jabr
type Percent = float where 0.0 <= it and it <= 100.0
type Email = str where it.contains("@")

fn discount(price: float, off: Percent) -> float = price * (1.0 - off / 100.0)

let to: Email = "ada@x.com"
print(discount(80.0, 25.0), to)
```

The rule is checked wherever a value gets that type: an argument, a result, a field, or a `let` with the type written out.

```jabr error E0303
type Percent = float where 0.0 <= it and it <= 100.0

fn discount(price: float, off: Percent) -> float = price * (1.0 - off / 100.0)

print(discount(80.0, 250.0))
```

These are the smallest kind of [contract](contracts.md). Putting the rule in the type means every function that takes a `Percent` is covered.

Without `where`, `type Name = str` just gives a type a second name.

## Inference

Inside functions, Jabr works types out. You write them for parameters, results and fields, where people read them.

```jabr error E0401
fn labels(ages: {str: int}) -> [str] =
  ages.items | map ((name, age) -> age + 1)
```

The checker finds this before anything runs. All of a list's items must have one type; for a mix, use a tuple or a sum type.

## Converting

Nothing converts by itself, except an `int` where a `float` is expected. These functions convert:

```jabr
print(str(42), int("42") + 1, float("2.5"), int(2.9), float(3))
```

`int` and `float` stop the program on text that isn't a number. To handle that case, check first with `is_digits`, or see [parsing input](errors.md#operations-that-may-fail).

`type_of(x)` gives the name of a value's type as text.
