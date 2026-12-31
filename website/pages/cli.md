# Command line

Every `jabr` command and option.

## Overview

| Command | What it does | Interpreter too |
|---|---|---|
| [`jabr run FILE`](#jabr-run) | Runs a program | yes |
| [`jabr check FILE`](#jabr-check) | Finds errors without running | yes |
| [`jabr test FILE`](#jabr-test) | Runs tests and random contract tests | yes |
| [`jabr prove FILE`](#jabr-prove) | Proves contracts | yes |
| [`jabr build FILE`](#jabr-build) | Makes an `.exe`, a `.wasm`, a web form or a JavaScript package | |
| [`jabr fmt FILE...`](#jabr-fmt) | Formats files | |
| [`jabr lsp`](#jabr-lsp) | Serves editors | |
| [`jabr new NAME`](#package-commands) | Starts a project | |
| [`jabr add NAME`](#package-commands) | Adds a package | |
| [`jabr deps`](#package-commands) | Downloads a project's packages | |
| [`jabr search WORD`](#package-commands) | Lists packages | |
| `jabr version` | Prints the version | yes |

With the interpreter, write `python -m jabr` in place of `jabr`.

## jabr run

```powershell
jabr run app.jabr one two
```

Checks the file, runs its top-level code, then calls `main()` if there is one. If there are errors, nothing runs. The words after the file name are the program's `args()`.

Put `--` before arguments that start with a dash, so that they go to the program: `jabr run app.jabr -- --json`.

## jabr check

```powershell
jabr check app.jabr --json
```

Finds syntax errors, wrong types, missing `match` cases, undeclared effects, unknown names and possible `none`s. It doesn't run anything. The interpreter's version also proves contracts if Z3 is installed.

## jabr test

```powershell
jabr test app.jabr
```

Runs the file's `test` blocks, then calls each function with an unproven contract with random inputs. See [Testing](testing.md).

## jabr prove

```powershell
jabr prove app.jabr
```

Lists each contract as `PROVEN`, `FAILS` or `RUNTIME`. See [Proofs](contracts.md#proofs). The native toolchain looks for the Z3 library in `JABR_Z3`, then in Python's `z3-solver` package, then on `PATH`.

## jabr build

```powershell
jabr build app.jabr -o app.exe
```

| Option | Result |
|---|---|
| (none) | A standalone `.exe` of about 1 MB |
| `--wasm` | A [WebAssembly](building.md#webassembly) module |
| `--form` | A [web page with a form](forms.md) for each `pub` function, `app.html` |
| `--js` | A [JavaScript package](javascript.md) with the file's `pub` functions, in the folder `app-js` |
| `--embed` | A 9 MB `.exe` that compiles the program when it starts; made automatically when there's [no linker](building.md#with-and-without-a-linker) |
| `-o NAME` | Where to write it |

## jabr fmt

```powershell
jabr fmt app.jabr lib.jabr
```

Rewrites files in the one standard layout. It keeps your line breaks and comments, and checks afterwards that the program still means the same. `jabr fmt --check FILE...` changes nothing, lists the files that aren't formatted, and ends with exit code 1 if there are any.

## jabr lsp

Starts the language server. Your editor runs this for you: see [Editors](editors.md).

## Package commands

| Command | |
|---|---|
| `jabr new NAME` | Makes a folder with `jabr.toml`, `main.jabr` and `.gitignore` |
| `jabr add NAME` | Adds the newest release of a registry package |
| `jabr add NAME "~1.2"` | Adds it with a version range |
| `jabr deps` | Downloads what `jabr.toml` asks for, and writes `jabr.lock` |
| `jabr deps --update` | Moves to newer releases that still fit |
| `jabr search` | Lists the registry |

See [Packages](packages.md).

## Options

`--json` makes `run`, `check`, `test` and `prove` print errors and results as [JSON](ai.md#machine-readable-output).

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Everything went well |
| 1 | The program has an error, a test failed, or a contract can be broken |
| 2 | The command was used wrongly, or a file can't be read |
