# Install Jabr

Try Jabr in the browser, or download it for Windows. There's also an interpreter for other systems.

## In the browser

The [playground](playground/index.html) checks, formats and runs programs in the page. Nothing is sent anywhere. It has the whole language except files, JSON, the network, keyboard input, arguments and environment variables.

## Windows

1. Download [jabr-0.1.0-windows-x64.zip](https://github.com/mortuzacreative/jabr/releases/download/v0.1.0/jabr-0.1.0-windows-x64.zip) (9 MB, for 64-bit Windows).
2. Unpack it where you want to keep it, such as `C:\jabr`.
3. Open a terminal in the unpacked folder, and try it:

```powershell
.\jabr run examples\hello.jabr
```

To write just `jabr` in any folder, add this one to your `PATH`. Run this in the same place, then open a new terminal:

```powershell
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$PWD", "User")
```

The program isn't code-signed yet, so Windows may warn that it doesn't know the publisher. To check that your download is complete and unchanged, compare the result of this with the `.sha256` file on the [release page](https://github.com/mortuzacreative/jabr/releases):

```powershell
Get-FileHash jabr-0.1.0-windows-x64.zip
```

You need nothing else, except for these:

| For | Install |
|---|---|
| `jabr prove` | Z3: `python -m pip install z3-solver` |
| `jabr add`, `deps`, `search` | [git](https://git-scm.com) |
| Running WebAssembly outside a browser | [Node.js](https://nodejs.org) |
| [Small executables](building.md#windows-executables) | [Rust](https://rustup.rs) with its GNU toolchain |

## Which toolchain?

| | Interpreter | Native toolchain |
|---|---|---|
| Needs | Python 3.10 or later | Nothing: it's the download above |
| Speed | Slow, fine for learning | Compiled to machine code |
| Commands | `run`, `test`, `check`, `prove` | Those, plus `build`, `fmt`, `lsp`, `new`, `add`, `deps`, `search` |
| Systems | Anywhere Python runs | Windows |

Both behave the same: they are compared on every test program, and on thousands of randomly written ones.

## The interpreter

Get the source:

```powershell
git clone https://github.com/mortuzacreative/jabr
```

Then, from the `jabr` folder:

```powershell
python -m jabr run examples/hello.jabr
```

On Windows, `.\jabr.cmd run examples\hello.jabr` does the same. There's nothing else to install, except Z3 if you want [contracts proven](contracts.md#proofs):

```powershell
python -m pip install z3-solver
```

## The native toolchain

This is the Windows download. To build it from the source instead, you need [Rust](https://rustup.rs) with its GNU toolchain. From the `jabr` folder:

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
```

```powershell
cd jabrc
```

```powershell
cargo +stable-x86_64-pc-windows-gnu build --release
```

The result is `jabrc\target\release\jabr.exe`. Add that folder to your `PATH`, and the command is just `jabr`:

```powershell
jabr run examples\hello.jabr
```

The rest of this documentation writes `jabr`. If you use the interpreter, read it as `python -m jabr`.

## Your first program

Save this as `hello.jabr`:

```jabr
let name = "world"
print("Hello, {name}!")
```

Run it with `jabr run hello.jabr`. Then [take the tour](tour.md), or [set up your editor](editors.md) to see errors as you type.
