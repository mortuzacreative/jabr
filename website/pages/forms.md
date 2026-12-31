# Forms

Turn a Jabr file into a calculator that anyone can use: one web page, in one file, that opens with a double-click.

## Make one

Put `pub` before each function that should get a form:

```jabr
type Percent = int where it >= 0 and it <= 100

# The commission on a sale, in whole cents.
pub fn commission(sales: int, rate: Percent = 5) -> int
  requires sales >= 0
  ensures result <= sales
  div(sales * rate, 100)
```

```powershell
jabr build commission.jabr --form
```

This writes `commission.html`. Open it in a browser, email it, or put it on a website. It works without the internet, and what people type never leaves their computer.

- Each parameter is a box, with its default filled in.
- The result changes as you type.
- The comment above the function explains the form.
- A file with several `pub` functions gets a button for each.

## Rules in plain words

Contracts and [types with rules](contracts.md) are checked on every calculation. A value that breaks one is marked, and no result is shown until it's changed:

| In the file | On the page |
|---|---|
| `where it >= 0 and it <= 100` | Must be at least 0 and at most 100 |
| `requires sales >= 0` | Sales must be at least 0 |
| `requires len(items) > 0` | Items must not be empty |
| `ensures result <= sales` | The result is at most sales |

Comparisons joined with `and` are put into words. Any other rule is checked just the same, but shown as it's written.

If a result breaks an `ensures`, it isn't shown: the function has a mistake.

## What each type looks like

| Type | On the form |
|---|---|
| `int`, `float`, `str` | A box to type in |
| `bool` | A check box |
| A sum type where no case has fields | A list to choose from |
| Another sum type | A list to choose from, then boxes for that case's fields |
| A record | A group of boxes |
| `[T]`, `{K: V}` | Any number of rows |
| `T?` | May be left empty |

A record is shown as a table in the result, and so is a list of records. For a function that returns `T ! E`, an `Err` is shown as the reason there's no result.

Names become labels: `monthly_price` is "Monthly price".

## Limits

- Numbers are typed without commas: `1500` or `12.5`.
- Amounts of money are best kept in whole cents, as Jabr has no exact decimals yet.
- The functions left out are the same as for a [JavaScript package](javascript.md#limits), and `jabr build` lists them.
- Don't edit the page: building again replaces it. For your own design, use a [JavaScript package](javascript.md).
