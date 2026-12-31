# Install Jabr

Try Jabr in the browser with nothing installed, or set up one of its two toolchains.

## In the browser

The [playground](playground/index.html) checks, formats and runs programs in the page. Nothing is sent anywhere. It has the whole language except files, JSON, the network and environment variables.

## Which toolchain?

| | Interpreter | Native toolchain |
|---|---|---|
| Needs | Python 3.10 or later | Rust, to build it once |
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

You need [Rust](https://rustup.rs) with its GNU toolchain. From the `jabr` folder:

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
