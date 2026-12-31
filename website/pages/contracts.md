# Contracts

State what a function needs and what it promises. Jabr proves it, tests it, or checks it while running.

## requires and ensures

```jabr
fn split_bill(total: int, people: int) -> int
  requires people > 0
  requires total >= 0
  ensures result * people >= total
  = div(total + people - 1, people)

print(split_bill(100, 3))
```

- `requires` is a condition on the arguments. The caller must make it true.
- `ensures` is a condition on the result, which is called `result`. The function must make it true.

Both go in the indented block under the signature, before the body. Several conditions can go on one line, separated by commas. After them, write `=` and an expression, or a block of steps.

A broken contract names the side that's at fault, with the values involved:

```jabr error E0301
fn split_bill(total: int, people: int) -> int
  requires people > 0
  = div(total, people)

fn per_guest(total: int, guests: [str]) -> int = split_bill(total, len(guests))

print(per_guest(100, []))
```

For a rule about a single value that comes up often, use a [type with a rule](types.md#types-with-a-rule): `type Pos = int where it > 0`.

## Three levels of checking

| Level | When | What it covers |
|---|---|---|
| Proof | `jabr prove`, and before running if Z3 is installed (interpreter) | Every possible input |
| Random tests | `jabr test` | 100 inputs for each function the prover couldn't settle |
| Runtime check | Every call | The values you really have |

You write the contract once. The strongest level that can handle it is used, and a proven `ensures` isn't checked again while running.

## Proofs

`jabr prove FILE` shows what holds for every input. It uses the [Z3](https://github.com/Z3Prover/z3) solver, which is a separate install: `python -m pip install z3-solver`.

```jabr prove
type Pos = int where it > 0
type Account = {owner: str, balance: int}

fn deposit(acct: Account, amt: Pos) -> Account
  ensures result.balance == acct.balance + amt
  = acct with balance: acct.balance + amt

fn withdraw(acct: Account, amt: Pos) -> Account
  requires amt <= acct.balance
  ensures result.balance == acct.balance - amt
  = acct with balance: acct.balance - amt

fn refund(acct: Account, paid: Pos) -> Account
  requires acct.balance >= 0
  ensures result.balance == acct.balance
  = acct | deposit paid | withdraw paid
```

Leave out `requires acct.balance >= 0` and the last proof fails: with a balance of -1, there isn't enough to withdraw. That's easy to overlook, and a proof doesn't.

When a contract can be broken, you get an example that breaks it:

```jabr prove error E0302
fn smaller(a: int, b: int) -> int
  ensures result <= a and result <= b
  = if a < b then b else a
```

### What the prover understands

Whole numbers and booleans, records of them, arithmetic, comparisons, `and`, `or`, `not`, `if`, `with`, `let`, early `return`, and `abs`, `min` and `max`. When a function calls another, the prover relies on the other's `ensures`, so proofs work one function at a time.

Text, lists, floats and loops are left to the other two levels. Those contracts are reported as `RUNTIME`.

### Fixing a failed proof

- If the counterexample can really happen, the code or the contract is wrong. Handle the case.
- If it can't, the prover is missing a fact the caller knows. State it: add a `requires`, use a type with a rule, or give the function you call an `ensures`.

```jabr prove
type Pos = int where it > 0
type Account = {owner: str, balance: int}

fn withdraw(acct: Account, amt: Pos) -> Account
  requires amt <= acct.balance
  = acct with balance: acct.balance - amt

fn pay(acct: Account, bill: Pos) -> Account =
  if bill <= acct.balance then withdraw(acct, bill) else acct
```

## Random tests

For the contracts the prover leaves open, `jabr test` makes inputs that fit the parameter types and looks for one that breaks the promise. See [Testing](testing.md#random-inputs).

## What to put in a contract

- **Limits on inputs** the types can't express: not empty, in range, sorted.
- **How the result relates to the input:** same length, never negative, nothing lost.
- **Not** a copy of the body. `ensures result == a + b` on `a + b` says nothing new.

A condition is ordinary Jabr, so it can call your own pure functions.

Use a contract for a mistake in the program. For something that can happen in normal use, such as bad input from a person, return an [error](errors.md) instead.
