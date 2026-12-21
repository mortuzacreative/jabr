# Editor support

`jabr lsp` is a language server: it speaks the Language Server Protocol over stdin and stdout,
so any editor with LSP support can use it. It gives you:

- **Errors as you type:** the full checker (types, effects, exhaustive `match`, unknown names)
  runs on every change, with the same messages and fixes as `jabr check`.
- **Formatting:** the editor's "format document" applies `jabr fmt`.
- **Outline:** the functions, types and tests of a file.

Build the native toolchain first (`cargo build --release` in `jabrc/`). Below, `JABR` is the
path to `jabrc/target/release/jabr.exe`, or just `jabr` if it is on your PATH.

## Neovim (0.10 or later, no plugins needed)

```lua
vim.filetype.add({ extension = { jabr = "jabr" } })
vim.api.nvim_create_autocmd("FileType", {
  pattern = "jabr",
  callback = function()
    vim.lsp.start({ name = "jabr", cmd = { "JABR", "lsp" }, root_dir = vim.fn.getcwd() })
  end,
})
```

Format with `:lua vim.lsp.buf.format()`.

## Helix (`languages.toml`)

```toml
[language-server.jabr]
command = "JABR"
args = ["lsp"]

[[language]]
name = "jabr"
scope = "source.jabr"
file-types = ["jabr"]
comment-token = "#"
indent = { tab-width = 2, unit = "  " }
language-servers = ["jabr"]
auto-format = true
```

## VS Code

VS Code needs an extension to start a language server. Any generic LSP client extension works:
point it at the command `JABR lsp` for files ending in `.jabr`.

## What it doesn't do yet

Hover, go to definition and completion aren't implemented; the server answers those requests
with a "not supported" error, which editors ignore.
