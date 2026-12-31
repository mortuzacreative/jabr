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

Install [Jabr from the VS Code Marketplace](https://marketplace.visualstudio.com/items?itemName=mortuzacreative.jabr): search for `Jabr` in the Extensions view, or run this. It's for 64-bit Windows.

```powershell
code --install-extension mortuzacreative.jabr
```

Then open a `.jabr` file. Without access to the Marketplace, download the [.vsix file](https://github.com/mortuzacreative/jabr/releases/download/v0.1.1/jabr-vscode-0.1.1-win32-x64.vsix) and choose **Install from VSIX...** in the `...` menu of the Extensions view.

You need nothing else: `jabr` comes with the extension. If you have your own on your `PATH`, or set one in the setting `jabr.path`, it uses that.

Besides everything in the list above, it adds syntax colours, also for `jabr` code blocks in Markdown, and buttons at the top right of a file to run and test it. The command palette has **Jabr: Prove Contracts** and **Jabr: Build Executable** too.

To format each time you save, add this to your settings:

```json
"[jabr]": { "editor.formatOnSave": true }
```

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
