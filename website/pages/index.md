# Jabr

A compact, statically typed language with contracts and effects in every function signature. Made to be written by AI and read by people.

<div class="hero">
<h1>Code that checks its own work</h1>
<p>Jabr is a small language with short syntax and strict checks. You state what a function needs and what it promises, and Jabr looks for a way to break it, often before the program runs.</p>
<div class="go"><a href="tour.html">Take the tour</a><a href="playground/index.html">Try it in your browser</a></div>
</div>

## A mistake, caught before running

`pay` can overdraw the account. Nobody wrote a test for that. Jabr's prover found an input that breaks the rule, without running the program:

```jabr prove error E0301
type Pos = int where it > 0
type Account = {owner: str, balance: int}

fn withdraw(acct: Account, amt: Pos) -> Account
  requires amt <= acct.balance
  ensures result.balance == acct.balance - amt
  = acct with balance: acct.balance - amt

fn pay(acct: Account, bill: Pos) -> Account = withdraw(acct, bill)
```

## What you get

- **Short code.** Types are inferred inside functions, data work reads left to right in [pipelines](pipelines.md), and there are no classes, semicolons or braces.
- **Honest signatures.** A function that reads files or uses the network [says so in its first line](effects.md). Everything else is pure.
- **No null, no exceptions.** A value that may be missing is `T?`, and an operation that may fail returns `T ! E`. The checker makes you [handle both](errors.md).
- **Contracts.** `requires`, `ensures` and types like `int where it > 0` are [proven, tested or checked while running](contracts.md).
- **Native speed.** Programs compile to machine code, a standalone `.exe`, or [WebAssembly](building.md).
- **Errors that tools can read.** Every error has a stable code, usually a suggested fix, and a [JSON form](ai.md) for editors and AI agents.

## A first look

```jabr
type User = {name: str, email: str, active: bool}

fn active_emails(users: [User]) -> [str] =
  users | where .active | map .email.lower | sort

let users = [
  User("Cy", "Cy@Example.com", true),
  User("Bob", "bob@example.com", false),
  User("Ada", "ADA@Example.com", true),
]
print(active_emails(users))
```

Every example in these pages is run by the interpreter and by the native compiler each time the site is built. The output you see is what they printed, and the build fails if the two differ.

## Where to go next

| If you want to | Read |
|---|---|
| See the whole language in twenty minutes | [A tour of Jabr](tour.md) |
| Set it up on your computer | [Install Jabr](install.md) |
| Look up a function | [Standard library](stdlib.md) |
| Understand an error message | [Error codes](error-codes.md) |
| Have an AI write Jabr for you | [Jabr with AI agents](ai.md) |

> Jabr is young: this is version 0.1. The language works and is heavily tested, but details may still change. [Limits](limits.md) lists what's missing.

## The name

Jabr is named after *al-jabr*, from the title of the book by Muhammad ibn Musa al-Khwarizmi (about 820 CE) that gave us the word "algebra". It means "restoring" or "completing".
