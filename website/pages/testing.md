# Testing

Tests live next to the code, and `jabr test` also hunts for bugs by itself.

## Writing tests

```jabr test
fn initials(name: str) -> str = name.split | map (w -> w[0].upper) | join

test "one letter for each word"
  initials("ada king lovelace") == "AKL"

test "no name, no letters"
  initials("") == ""

test "extra spaces don't matter"
  let messy = "  ada   lovelace "
  initials(messy) == initials("ada lovelace")
```

A test is an indented block. It passes when its last line is `true`. Earlier lines can set things up. `jabr run` skips tests, so they can stay in the file.

Run them with `jabr test FILE`. Each test runs on its own: an error stops only that test. The command ends with exit code 1 if anything failed.

```jabr test error E0708
fn initials(name: str) -> str = name.split(" ") | map (w -> w[0].upper) | join

test "one letter for each word"
  initials("ada lovelace") == "AL"

test "extra spaces don't matter"
  initials("ada  lovelace") == "AL"
```

## Random inputs

If a function has an `ensures` that wasn't [proven](contracts.md#proofs), or a result type with a rule, `jabr test` calls it with 100 random inputs:

```jabr test
fn clean(tags: [str]) -> [str]
  ensures len(result) <= len(tags)
  ensures result | all (t -> t == t.trim)
  = tags | map .trim | where (t -> t != "") | unique
```

When an input breaks the promise, Jabr looks for the smallest one that still does:

```jabr test error E0302
type Item = {name: str, price: float, qty: int}

fn total(items: [Item]) -> float
  ensures result >= 0.0
  = items | map (i -> i.price * i.qty) | sum
```

Nothing said a price or a quantity can't be negative. With `type Price = float where it >= 0.0` and `type Qty = int where it >= 0`, the test passes.

- Inputs are built from the parameter types, including records, sum types, lists, maps, optionals and types with a rule.
- Inputs that break a `requires` are skipped.
- Any error counts as a failure, such as overflow or division by zero.
- The inputs are the same each time, so a failure can be repeated.
- Only functions without `uses` are called, so nothing outside is touched. Functions with parameters of type `any` or a function type aren't tested.

## Results for tools

`jabr test FILE --json` prints each test's name, line and result, with the error if it failed. See [Jabr with AI agents](ai.md#machine-readable-output).
