# Packages

Start a project, add packages from the registry or from git, and publish your own.

## Start a project

```powershell
jabr new shop
```

This makes a folder `shop` with a `main.jabr` and a `jabr.toml`:

```toml
[package]
name = "shop"
version = "0.1.0"

[dependencies]
```

Package commands need the [native toolchain](install.md#the-native-toolchain) and `git`. Programs that use packages also run in the interpreter.

## Add a package

In the project's folder:

```powershell
jabr add text
```

It adds `text = "^1.0.0"` to `jabr.toml` and downloads the package. Then `use text` works in every file of the project:

```jabr only
use text

print(text.slug("Hello, World!"))
print(text.table([["name", "qty"], ["pen", "3"]]))
```

`jabr search` lists the packages in the registry, and `jabr search csv` looks for a word.

## Available packages

| Package | For | Main functions |
|---|---|---|
| `text` | laying out text | `table`, `wrap`, `pad_left`, `pad_right`, `center`, `truncate`, `slug`, `title`, `indent` |
| `csv` | reading and writing CSV | `parse`, `records`, `format`, `format_records` |
| `dates` | calendar dates | `parse`, `date`, `iso`, `long`, `add_days`, `add_months`, `days_between`, `weekday`, `today` |

Their source, with comments, contracts and tests, is in [packages](https://github.com/mortuzacreative/jabr/tree/main/packages).

```jabr only
use csv
use dates

fn main() -> none uses io
  match csv.records("name,born\nAda,1815-12-10\n")
    Ok(rows) ->
      for r in rows
        match dates.parse(r["born"])
          Ok(d) -> print("{r["name"]} was born on a {dates.weekday(d)}")
          Err(e) -> print("bad date: {e}")
    Err(e) -> print("bad CSV: {e}")
```

## Where packages come from

```toml
[dependencies]
text = "^1.2"                                                        # the registry
colors = { git = "https://github.com/someone/colors", version = "~0.3" }
pinned = { git = "https://github.com/someone/pinned", rev = "v1.2" }
shared = { path = "../shared" }
```

| Range | Accepts |
|---|---|
| `^1.2` or `1.2` | 1.2.0 up to, not including, 2.0.0 (for `^0.3`: below 0.4.0) |
| `~1.2` | any 1.2.x |
| `=1.2.3` | exactly that |
| `>=1.0, <1.5` | both conditions |
| `*` | anything |

The newest release that fits is used. `rev` picks a tag, branch or commit instead.

## The lock file

`jabr deps` downloads everything in `jabr.toml` into `.jabr/deps` and writes the exact commits to `jabr.lock`. Later runs use those same commits, so everyone gets the same code. Commit `jabr.lock`, and leave `.jabr` out of git.

`jabr deps --update` moves to the newest releases your ranges allow.

## Publish a package

1. Make a git repository with a `lib.jabr`, which is what `use NAME` loads. Other files are reached as `use NAME.file`.
2. Mark what others may use as `pub`.
3. Tag a release: `v1.0.0`.
4. Open a pull request that adds a line to [registry/index.toml](https://github.com/mortuzacreative/jabr/blob/main/registry/index.toml):

```toml
name = { git = "https://github.com/you/name", description = "What it does, in one line" }
```

A repository can hold several packages. Add `dir = "folder/name"`, and put the folder's name in front of its tags: `name-v1.0.0`.

To use a registry of your own, write `[registry]` with `index = "URL or folder"` in `jabr.toml`, or set the `JABR_REGISTRY` environment variable.
