# Packages

Jabr packages kept in this repository. Add one to a project with `jabr add NAME`; `use NAME`
then loads its `lib.jabr`.

| Package | What it does | For example |
|---|---|---|
| `text` | Padding, wrapping, cutting and laying out text | `text.table(rows)`, `text.wrap(s, 60)`, `text.slug("Hello, World!")` |
| `csv` | Reads and writes CSV: quoted cells, records by column name | `csv.records(file_text)?`, `csv.format(rows)` |
| `dates` | Calendar dates: reading, writing, days and months, weekdays | `dates.parse("2024-02-09")?`, `dates.add_months(d, 1)`, `dates.weekday(d)` |

Each has its tests and contracts beside the code: `jabr test packages/text/lib.jabr`.

To release a new version, tag it with the package's name in front: `text-v1.1.0`.
