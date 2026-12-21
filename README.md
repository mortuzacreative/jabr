# Jabr

A compact, AI-first programming language: Python-like brevity, strong types, contracts, and effects in every function signature. See [SPEC.md](SPEC.md) for the language design.

This folder holds the **Phase 1 reference interpreter**, written in Python. It's slow (a tree-walking interpreter), but it fixes the language's behaviour precisely, and its test suite will check the future native compiler.

## Quick start

Needs Python 3.10 or later. Contract proofs also need `z3-solver` (optional).

```powershell
.\jabr.cmd run examples\hello.jabr
```

```powershell
.\jabr.cmd test examples\bank.jabr
```

```powershell
.\jabr.cmd check examples\orders.jabr --json
```

Without the launcher: `python -m jabr run FILE` from this folder.

| Command | What it does |
|---|---|
| `jabr run FILE` | Runs top-level code, then `main()` if it exists |
| `jabr test FILE` | Runs the file's `test` blocks |
| `jabr check FILE` | Type-checks and proves contracts, without running |
| `jabr prove FILE` | Lists every contract as proven, failing, or left to runtime |
| `--json` | Errors and test results as JSON, for editors and AI agents |

## Native checker (no Python needed)

`jabrc/` is the start of the native Jabr toolchain, written in Rust with no third-party libraries. It already does `jabr check`: the full lexer, parser, type checker, effect checks and module loading. It's about 10× faster than the Python checker.

```powershell
cd jabrc
cargo build --release
.\target\release\jabr.exe check ..\examples\bank.jabr
```

It gives **exactly the same errors** as the Python version on every example, benchmark and test program (89 programs, 41 with errors). Check that yourself with `python tests/compare_native.py`.

Not native yet: running programs, `jabr test` and contract proofs. Those still use `python -m jabr`. Native code generation (Cranelift) is the next phase.

## A taste

```
type Pos = int where it > 0
type Account = {owner: str, balance: int}

fn withdraw(acct: Account, amt: Pos) -> Account
  requires amt <= acct.balance
  ensures result.balance == acct.balance - amt
  = acct with balance: acct.balance - amt

test "withdraw lowers the balance"
  withdraw(Account("x", 10), 4).balance == 6
```

Breaking a contract gives an error with the values involved and a suggested fix:

```
bank.jabr:19:9: error[E0301]: requires failed for fn withdraw: amt <= acct.balance
  19 | withdraw(after, 500)
     |         ^
  values: acct = Account(owner: "ada", balance: 120), amt = 500
  fix: the caller must pass values where `amt <= acct.balance` is true
```

## What the interpreter checks

| Check | When |
|---|---|
| Types everywhere: arguments, returns, fields, operators, lambdas | **Before running** (type inference), and again at runtime |
| Unknown names, fields and types, with "did you mean" | Before running |
| `match` covers every case (variants, `Ok`/`Err`, `true`/`false`) | Before running |
| Using a value that might be `none` | Before running |
| Effects (`uses io` etc.) | Before running (direct calls), and at runtime (calls through lambdas) |
| `requires` / `ensures` / refinement types (`where`) | **Proven before running** with Z3 where possible; the rest at runtime |
| Integer overflow, division by zero | At runtime |

`jabr run` and `jabr test` refuse to start if the checker finds errors, so none of the program runs. See the roadmap in [SPEC.md](SPEC.md).

## Contract proofs

With Z3 installed (`python -m pip install z3-solver`), Jabr proves contracts for **every possible input** before running:

```powershell
.\jabr.cmd prove examples\bank.jabr
```

```
PROVEN   examples/bank.jabr:6  fn deposit: ensures result.balance == acct.balance + amt
PROVEN   examples/bank.jabr:15  call to withdraw: requires amt <= acct.balance
...
10 proven, 0 failing, 0 left to runtime checks
```

A contract that can be broken is an error, with a counterexample:

```
contracts.jabr:16:55: error[E0301]: requires failed for fn withdraw: amt <= acct.balance
  16 | fn pay(acct: Account, bill: Pos) -> Account = withdraw(acct, bill)
  values: acct = Account(owner: ?, balance: 0), amt = 1
  fix: the caller must make sure `amt <= acct.balance` holds, e.g. check it with an `if` first
```

A proven `ensures` is no longer checked at runtime. Contracts the prover can't decide (strings, lists, floats, loops) stay as runtime checks. Without Z3, everything is checked at runtime as before.

Example of errors found before running:

```
demo.jabr:5:3: error[E0705]: this match doesn't handle Dot
demo.jabr:9:29: error[E0602]: User has no field or function 'emial'
  fix: did you mean 'email'?
demo.jabr:11:47: error[E0403]: can't use `*` on int? and int
  fix: this value might be none: handle it with `?`, `match`, or unwrap_or(value, default)
demo.jabr:13:36: error[E0401]: return value of fn labels: expected [str], got [int]
```

## Layout

| Path | Contents |
|---|---|
| `jabr/lexer.py` | Text to tokens, including indentation |
| `jabr/parser.py` | Tokens to syntax tree |
| `jabr/checker.py` | Static effect checks |
| `jabr/typecheck.py` | Static type checker: inference, exhaustive match, none checks |
| `jabr/prove.py` | Contract proofs with Z3 |
| `jabr/interp.py` | Evaluator with type, contract and effect checks |
| `jabr/stdlib.py` | Built-in functions |
| `examples/` | Example programs, each with tests |
| `tests/` | Interpreter test suite: `python -m unittest discover tests` |
| `jabrc/` | Native front end in Rust (`jabr check`) |
| `tests/compare_native.py` | Checks the native and Python checkers agree |
| `bench/` | Speed benchmarks of other languages |

## License

MIT. See [LICENSE](LICENSE).
