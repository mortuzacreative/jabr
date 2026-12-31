# Building programs

Turn a program into an `.exe` that runs on its own, or into WebAssembly for the web.

## Windows executables

```powershell
jabr build app.jabr
```

This writes `app.exe`, about 1 MB [with a linker](#with-and-without-a-linker). It runs on any 64-bit Windows computer with nothing else installed, and includes all the program's modules and packages. It starts in about 17 ms.

- All errors the checker can find are reported when you build.
- Every safety check stays in: contracts, overflow, list positions, division by zero.
- Your source isn't in the small file, except for the lines quoted in error messages.

### With and without a linker

The small file needs a linker, which Jabr takes from Rust's GNU toolchain if you have it. Install [Rust](https://rustup.rs), then:

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
```

Without a linker, `jabr build` makes a file of about 9 MB that holds the compiler too, and compiles the program each time it starts. It needs nothing else either, and it does contain your source. `--embed` asks for this kind of file.

## WebAssembly

```powershell
jabr build app.jabr --wasm
```

This writes `app.wasm`. Run it with [Node.js](https://nodejs.org):

```powershell
node C:\jabr\wasm\run.mjs app.wasm
```

`run.mjs` is in the `wasm` folder of the download, or `jabrc/wasm` in the repository. `jabr build` prints the full command.

To call single functions from an app instead of running the whole program, make a [JavaScript package](javascript.md).

In a web page, use `runModule` from [jabrc/wasm/host.mjs](https://github.com/mortuzacreative/jabr/blob/main/jabrc/wasm/host.mjs), which supplies printing, text and memory management:

```js
import { runModule } from "./host.mjs";

const bytes = new Uint8Array(await (await fetch("app.wasm")).arrayBuffer());
const code = await runModule(
  bytes,
  (text) => console.log(text),    // what the program prints
  (text) => console.error(text),  // an error that stopped it
);
```

The whole language works, with the same output and error messages, except what a web page can't do: files, JSON, the network, keyboard input, arguments and environment variables. Run long programs in a [Web Worker](https://developer.mozilla.org/en-US/docs/Web/API/Web_Workers_API), so that the page stays responsive. The [playground](playground/index.html) works this way.

## How it works

1. The program is read, type-checked and checked for effects.
2. It's translated to machine code by [Cranelift](https://cranelift.dev), or to WebAssembly by Jabr itself.
3. For an `.exe`, the machine code is linked with a small runtime library that has the built-in functions and the garbage collector.

`jabr run` does steps 1 and 2 in memory and starts the program at once.

## Memory

You never free memory yourself. Values that nothing uses any more are found and freed by a garbage collector, which runs only at certain safe points in the program.
