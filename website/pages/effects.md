# Effects

A function says what it touches outside itself. If it says nothing, it touches nothing.

## Declaring effects

```jabr
fn total(prices: [float]) -> float = sum(prices)

fn show_total(prices: [float]) -> none uses io =
  print("total: {total(prices)}")

show_total([1.5, 2.5])
```

`uses` comes after the result type. `total` has none, so it's *pure*: it gives the same answer for the same arguments and changes nothing. `show_total` prints, so it needs `io`.

| Effect | Covers | Functions |
|---|---|---|
| `io` | screen, keyboard, arguments, environment, clock, random numbers | `print`, `read_line`, `args`, `env`, `now`, `random` |
| `fs` | files and folders | `read_file`, `write_file`, `append_file`, `file_exists`, `list_dir` |
| `net` | network | `http_get`, `http_post` |
| `db` | databases | none built in yet |

Write several with commas: `uses fs, io`.

## Forgetting one is an error

```jabr error E0501
fn total(prices: [float]) -> float
  print("adding up {len(prices)} prices")
  sum(prices)
```

Effects spread to callers: a function that calls one with `uses net` needs `uses net` too. So the first line of a function tells you everything it can reach, however deep the calls go.

## Why it helps

- **Reviewing:** a change that makes a pricing function use the network shows up in its signature.
- **Trusting code you didn't write:** a package function without `uses` can't read your files or send anything anywhere.
- **Testing:** pure functions need no setup. Jabr can call them with [random inputs](testing.md#random-inputs) by itself, because nothing can go wrong outside.

## Keep effects at the edge

Put the thinking in pure functions and the reading and printing around them:

```jabr
fn summary(text: str) -> str
  let words = text.split
  "{len(text.lines)} lines, {len(words)} words, {len(words | unique)} different"

fn main() -> none uses fs, io =
  match read_file("notes.txt")
    Ok(text) -> print(summary(text))
    Err(_) -> print(summary("no file here\nso this text will do"))
```

`summary` is easy to test, and only `main` needs a file.

## Lambdas and effects

A lambda has no signature. When it's written directly in a call, the function around it needs the effect. When it's passed on and called later, it may do only what the function calling it declares, which is checked while the program runs:

```jabr error E0501
fn twice(f: int -> none) -> none
  f(1)
  f(2)

twice(n -> print(n))
```

With `uses io` on `twice`, this prints both numbers. The same goes for a function passed by its name, so code you call can't be made to do more than its signature says.

Top-level code and tests may use any effect.
