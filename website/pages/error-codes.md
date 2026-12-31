# Error codes

What each error means, how to fix it, and a small program that causes it.

An error shows its place, its code, and often a fix:

```text
app.jabr:4:9: error[E0602]: User has no field or function 'emial'
  4 | print(u.emial)
    |         ^
  fix: did you mean 'email'?
```

The first two digits after the E give the kind. Search for a code with the box at the top of the page. The codes don't change between versions.

## Reading the file (E01, E02)

### E0102: Tab used for indentation

Blocks are indented with spaces, two for each level. Set your editor to insert spaces.

```jabr error E0102
if true
	print("hi")
```

### E0103: First line is indented

The first line of a file can't be indented.

```jabr error E0103
  print("hi")
```

### E0104: Indentation doesn't match

A line goes back to a level that no block above it has. Line it up with the block it belongs to.

```jabr error E0104
if true
    print("a")
  print("b")
```

### E0105: Bracket without its partner

A `(`, `[` or `{` is never closed, or a closing one has no opening.

```jabr error E0105
print([1, 2)
```

### E0106: Unexpected character

The character isn't used in Jabr. Coming from another language, write `and`, `or` and `not` for `&&`, `||` and `!`.

```jabr error E0106
print(true && false)
```

### E0107: String without an end

The closing quote is missing. For text over several lines, use `"""`.

```jabr error E0107
print("hello)
```

### E0108: Unknown escape

After `\` in a string, only `n`, `t`, `r`, `0`, `"`, `\`, `{` and `}` have a meaning. For a plain backslash, write `\\`, or use a raw string: `r"C:\data"`.

```jabr error E0108
print("C:\data")
```

### E0109: Bad {...} in a string

A `{` in a string starts an expression, so it needs one, and a `}`. For a plain brace, write `\{`.

```jabr error E0109
print("set: {}")
```

### E0110: Bad number

The number isn't written in a way Jabr knows.

```jabr error E0110
print(0xZZ)
```

### E0201: Syntax error

The parser expected something else here. The message says what. Common causes are a missing `=`, a missing bracket, or a word that's a keyword.

```jabr error E0201
fn double(x: int) = -> x * 2
```

## Contracts (E03)

### E0301: requires failed

The function was called with arguments it doesn't accept. Fix the caller, or handle the case before calling. See [Contracts](contracts.md).

```jabr error E0301
fn half(n: int) -> int
  requires n % 2 == 0
  = div(n, 2)

print(half(7))
```

### E0302: ensures failed

The function gave a result that breaks its own promise. The function is at fault, not the caller.

```jabr error E0302
fn biggest(xs: [int]) -> int
  ensures xs | all (x -> x <= result)
  = xs[0]

print(biggest([1, 5, 2]))
```

### E0303: Value breaks its type's rule

The type has a `where` rule, and the value doesn't fit it. Check the value before giving it this type.

```jabr error E0303
type Percent = int where it >= 0 and it <= 100

let p: Percent = 120
```

### E0304: Contract isn't a bool

A `requires`, `ensures` or `where` must be true or false.

```jabr error E0304
fn half(n: int) -> int
  requires n
  = div(n, 2)
```

## Types (E04)

### E0401: Wrong type

A value has a different type than the place it's used in. The message gives both types. If the value may be `none`, see [Missing values](errors.md#values-that-may-be-missing).

```jabr error E0401
fn greet(name: str) -> str = "hi {name}"

print(greet(42))
```

### E0402: Can't compare these

The two sides have different types, or a type that has no order. Convert one side first.

```jabr error E0402
print("10" == 10)
```

### E0403: Operator doesn't fit

The operator doesn't work on these types. To put a number in text, write `"{n}"`.

```jabr error E0403
print("total: " + 3)
```

### E0404: Unknown type

There's no type with this name. Check the spelling, or import it with `use`. A [type letter](functions.md#functions-for-any-type) must be in one of the function's parameters.

```jabr error E0404
fn age(u: Usr) -> int = 3
```

### E0405: Assigning a different type

A variable keeps the type it started with.

```jabr error E0405
var count = 0
count = "many"
```

### E0406: Can't loop over this

`for` goes over a list, a map or a string. To count, use `range(n)`.

```jabr error E0406
for i in 5
  print(i)
```

### E0407: Condition isn't a bool

`if`, `while` and match guards need `true` or `false`. Write the comparison: `n != 0`, `len(xs) > 0`.

```jabr error E0407
let n = 3
if n
  print("some")
```

### E0410: Wrong arguments

Too many or too few arguments, or a name the function doesn't have.

```jabr error E0410
fn area(w: float, h: float) -> float = w * h

print(area(2.0))
```

### E0411: Not a function

Something that isn't a function was called.

```jabr error E0411
let total = 5
print(total(3))
```

### E0412: Can't be a map key

Lists and maps can't be keys, or be inside a tuple that is one. Use a tuple or a record.

```jabr error E0412
print({[1, 2]: "a"})
```

### E0420: Bad argument to a built-in function

The type is right, but the function can't use this value: the largest of nothing, the root of a negative number, and so on.

```jabr error E0420
print(max([]))
```

## Effects (E05)

### E0501: Effect not declared

The function does something its signature doesn't mention, or calls a function that does. Add `uses`, or move that part out. See [Effects](effects.md).

A function that calls one it was given, as in `f(x)`, needs the effects of that one too. This is checked while the program runs.

```jabr error E0501
fn hello() -> none =
  print("hi")
```

### E0502: Unknown effect

The effects are `io`, `fs`, `net` and `db`.

```jabr error E0502
fn hello() -> none uses screen =
  none
```

## Names and modules (E06)

### E0601: Unknown name

Nothing with this name can be reached from here. It may be misspelled, defined later, or defined inside another block.

```jabr error E0601
let count = 1
print(cuont)
```

### E0602: No such field or function

The record has no field with this name, and there's no function with it either.

```jabr error E0602
type User = {name: str}

print(User("Ada").nmae)
```

### E0603: Name defined twice in a block

To change a value, use `var` and assign without `let`.

```jabr error E0603
let x = 1
let x = 2
```

### E0604: Changing a let

Only `var` names can change.

```jabr error E0604
let x = 1
x = 2
```

### E0605: Defined twice in a file

Two functions or types in one file have the same name.

```jabr error E0605
fn f() -> int = 1
fn f() -> int = 2
```

### E0606: Module isn't available

Modules that start with `std` are planned, but don't exist yet. The [built-in functions](stdlib.md) need no `use`.

```jabr error E0606
use std.http
```

### E0607: Module not found

There's no such file. `use a.b` looks for `a/b.jabr`, from the folder of this file, or in the package `a`. For a package, run `jabr deps`.

```jabr error E0607
use helpers
```

### E0608: Not public

The module has no such item, or the item isn't marked `pub`.

```jabr only file=lib.jabr
pub fn shown() -> int = hidden()

fn hidden() -> int = 1
```

```jabr error E0608
use lib

print(lib.hidden())
```

### E0609: Circular import

Two modules use each other, directly or through others. Move what they share into a third.

```jabr error E0609
use main
```

## While running (E07)

These are found when the program runs, except for E0702, E0704, E0705, E0713 and E0714, which the checker finds first.

### E0702: ? where it can't pass anything up

`?` returns early from the function around it. So that function must return a result with the same error type, or an optional. At the top level, use `match` or `unwrap_or`.

```jabr error E0702
fn first_word(text: str) -> str = first(text.split)?
```

### E0703: Integer overflow

The result doesn't fit in 64 bits. Use `float` if you need larger, less exact numbers.

```jabr error E0703
print(pow(10, 30))
```

### E0704: Pattern doesn't fit

The pattern can never match a value of this type, or lists the wrong number of fields.

```jabr error E0704
type Shape = Circle(r: float) | Rect(w: float, h: float)

fn width(s: Shape) -> float =
  match s
    Circle(r) -> r * 2.0
    Rect(w) -> w
```

### E0705: Case not handled

A `match` misses a possible value. Add the arms it names, or a `_` arm.

```jabr error E0705
fn text(on: bool) -> str =
  match on
    true -> "on"
```

### E0706: Assertion failed

An `assert` was false.

```jabr error E0706
assert(1 > 2, "one isn't more than two")
```

### E0707: Division by zero

With `/`, `%` or `div`. Check for 0 first, or require it: `requires n != 0`.

```jabr error E0707
let n = 0
print(10 / n)
```

### E0708: Position or key doesn't exist

The list is shorter, or the map doesn't have the key. `get` gives `none` instead of stopping.

```jabr error E0708
print({"a": 1}["b"])
```

### E0709: Can't convert

The text isn't a number. Check with `is_digits` first.

```jabr error E0709
print(int("12 apples"))
```

### E0710: Program gave up

From `panic`, or from `unwrap` on an error or `none`.

```jabr error E0710
print(unwrap(first([])))
```

### E0711: Stack overflow

Too many calls inside each other, nearly always because a function that calls itself never stops. Check that each call gets closer to the case that ends it.

```text
main.jabr:1:24: error[E0711]: stack overflow: more than 100000 nested calls (in fn f)
  1 | fn f(n: int) -> int = f(n + 1)
    |                        ^
```

### E0713: return outside a function

`return` only works inside a function.

```jabr error E0713
return 5
```

### E0714: break or continue outside a loop

`break` and `continue` only work inside a `for` or `while`. A lambda is a function of its own, so it can't leave the loop around it: use a `for` loop instead of the lambda.

```jabr error E0714
for limit in [2, 3]
  print([1, 2, 3] | map (x -> if x == limit then break else x))
```

## Compiling (E08)

Only the native toolchain and WebAssembly give these.

### E0801: Not supported when compiling

The program is correct, but the compiler can't translate this part yet. The interpreter can run it: `python -m jabr run FILE`. [Limits](limits.md#differences-between-the-versions) lists the cases and what to write instead.

### E0802: Internal compiler error

A bug in Jabr, not in your program. Please [report it](https://github.com/mortuzacreative/jabr/issues) with the program that caused it.

### E0803: Formatting would change the program

`jabr fmt` checks its own work. If the formatted file wouldn't mean the same, it leaves the file as it was and gives this error. That's a bug in Jabr: please [report it](https://github.com/mortuzacreative/jabr/issues) with the file.
