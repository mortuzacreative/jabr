# Jabr for VS Code

[Jabr](https://mortuzacreative.github.io/jabr/) is a small language with short syntax and strict checks. This extension gives you:

- **Errors as you type**, with the same messages and fixes as `jabr check`. Each error code links to its explanation.
- **Quick fixes** for misspelled names, missing `match` arms, `let` that should be `var`, and missing `uses`.
- **Completion**, including the fields and functions that fit the value before a `.`
- **Types on hover, go to definition, find references and rename** across the project's files.
- **Formatting** with `jabr fmt`, and an outline of functions, types and tests.
- **Syntax colours**, also for `jabr` code blocks in Markdown.

The buttons at the top right of a Jabr file run or test it. The command palette also has **Jabr: Prove Contracts**, **Jabr: Build Executable** and **Jabr: Restart Language Server**.

## Which jabr it uses

1. The one in the setting `jabr.path`, if you set it
2. The one on your `PATH`
3. The one that comes with the Windows version of this extension

To format each time you save, add this to your settings:

```json
"[jabr]": { "editor.formatOnSave": true }
```

If something doesn't work, look at **Output > Jabr**, and [report it](https://github.com/mortuzacreative/jabr/issues).
