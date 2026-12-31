# Editor support

`jabr lsp` is a language server: it speaks the Language Server Protocol over stdin and stdout,
so any editor with LSP support can use it. It gives you:

- **Errors as you type:** the full checker (types, effects, exhaustive `match`, unknown names)
  runs on every change, with the same messages and fixes as `jabr check`.
- **Quick fixes:** the fixes that can be made mechanically, as code actions: change a misspelled
  name to the one suggested ("did you mean 'email'?"), add the arms a `match` is missing (or a
  `_ ->` arm), change a `let` that's assigned to into `var`, and add the `uses` a function needs.
- **Formatting:** the editor's "format document" applies `jabr fmt`.
- **Hover:** the type of a name (`xs: [int]`, `greet: (User) -> str`), also after a dot.
- **Go to definition:** for variables, parameters, functions, types, constructors and fields, also
  in other modules.
- **Find references:** every use of a variable, parameter, function, type, constructor or field,
  in all the project's files, unsaved changes included. The ones in the file are highlighted.
- **Rename:** changes all of those at once: dot calls, patterns, imports, named arguments and
  names inside `"{...}"` too. The result is checked before anything changes: if the new name
  would clash, hide another name or break something, nothing is renamed and you're told why.
- **Completion:** after `.`, the record's fields and the functions that fit the value (string
  functions after a `str`); after `|`, pipeline steps; elsewhere, names in scope, functions,
  types, builtins and keywords.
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

Install [Jabr from the VS Code Marketplace](https://marketplace.visualstudio.com/items?itemName=mortuzacreative.jabr)
(`code --install-extension mortuzacreative.jabr`). It brings its own `jabr`. Its source is in
[vscode/](vscode/README.md).

`python tools/vscode.py` makes the `.vsix` from the release that `tools/release.py` made. With
`--test` it's then installed in VS Code, in a temporary profile, and tested there
(`vscode/test/suite.js`).

## What it doesn't do yet

There's no signature help; the server answers that request with a "not supported" error, which
editors ignore.
