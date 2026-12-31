# Editors

Errors as you type, completion, renaming and more, in any editor that supports language servers.

## What you get

- **Errors as you type**, the same ones `jabr check` finds.
- **Quick fixes** for misspelled names, missing `match` arms, a `let` that should be `var`, and missing `uses`.
- **Formatting** with the standard layout.
- **Types** when you point at a name.
- **Go to definition** and **find references**, across files.
- **Rename**, everywhere at once. If the new name would clash or change what the program does, nothing is renamed and you're told why.
- **Completion** of fields, functions that fit the value, pipeline steps and names.
- **Outline** of a file's functions, types and tests.

It's built into the [native toolchain](install.md#the-native-toolchain) as `jabr lsp`. The settings below expect `jabr` on your `PATH`; otherwise, write the full path to `jabr.exe`.

## VS Code

There's no Jabr extension yet. Install a generic language-server client extension, and set it to run `jabr lsp` for files ending in `.jabr`.

## Neovim

Version 0.10 or later, no plugins needed. Add this to `init.lua`:

```lua
vim.filetype.add({ extension = { jabr = "jabr" } })
vim.api.nvim_create_autocmd("FileType", {
  pattern = "jabr",
  callback = function()
    vim.lsp.start({ name = "jabr", cmd = { "jabr", "lsp" }, root_dir = vim.fn.getcwd() })
  end,
})
```

## Helix

Add this to `languages.toml`:

```toml
[language-server.jabr]
command = "jabr"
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

## Other editors

Any client for the Language Server Protocol works. Start `jabr lsp`; it talks over standard input and output.
