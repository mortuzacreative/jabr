# Example programs

Complete programs to read, run and change. They're all in the repository's [examples](https://github.com/mortuzacreative/jabr/tree/main/examples) folder.

## Bank account

Contracts and types with rules, on the smallest useful example.

@include examples/bank.jabr

Its contracts can be proven, and it has tests:

@include examples/bank.jabr prove

## Unpaid orders

Records inside records, and a pipeline that filters, computes and sorts.

@include examples/orders.jabr

## Reading settings

Errors as values: three ways an input can go wrong, all handled.

@include examples/errors.jabr

## To-do list

A command-line tool that keeps its list in a JSON file. It reads its arguments with list patterns, and only the functions that touch the file say `uses fs`.

@include examples/todo.jabr

Try it:

```powershell
jabr run examples/todo.jabr add "buy milk"
```

```powershell
jabr run examples/todo.jabr list
```

## Log summary

Reads a log file, skips lines it doesn't understand, and counts what's left by level, component and message.

@include examples/logstat.jabr check
