# Token benchmark: Python vs Jabr

Ten small programs, each written three ways. All three versions print the same output (checked by `verify.py`).

- **Python**: idiomatic Python 3.12 with type hints.
- **Python, same safety**: Python that checks what Jabr checks: argument, return and field types on every call
  (`@typed`), immutable records, contracts as explicit checks, and exhaustive `match`.
- **Jabr**: the Jabr version, where those checks are built in.

Tokens counted with tiktoken `o200k_base` (GPT-4o family). Claude's tokenizer isn't public,
so treat these as a close proxy, not exact Claude numbers.

| Program | Python | Python, same safety | Jabr | Jabr saves vs Python | Jabr saves vs same safety |
|---|---|---|---|---|---|
| 01_users | 111 | 125 | 97 | 13% | 22% |
| 02_fizzbuzz | 78 | 86 | 74 | 5% | 14% |
| 03_word_count | 69 | 77 | 72 | -4% | 6% |
| 04_shapes | 114 | 151 | 87 | 24% | 42% |
| 05_bank | 127 | 149 | 88 | 31% | 41% |
| 06_errors | 92 | 100 | 102 | -11% | -2% |
| 07_fib | 43 | 51 | 40 | 7% | 22% |
| 08_orders | 219 | 242 | 201 | 8% | 17% |
| 09_grades | 90 | 90 | 72 | 20% | 20% |
| 10_palindrome | 75 | 83 | 75 | 0% | 10% |
| 11_commands | 117 | 125 | 111 | 5% | 11% |
| 12_config | 137 | 145 | 117 | 15% | 19% |
| 13_log_levels | 126 | 134 | 112 | 11% | 16% |
| 14_recursive | 116 | 127 | 104 | 10% | 18% |
| 15_latest | 75 | 75 | 85 | -13% | -13% |
| **Total** | **1589** | **1760** | **1437** | **10%** | **18%** |

The same-safety programs also need the shared `safety.py` checker (683 tokens), which isn't included above.
In practice you'd install a library such as beartype instead.

## Totals by measure

| Measure | Python | Python, same safety | Jabr |
|---|---|---|---|
| tokens (o200k_base) | 1589 | 1760 | 1437 |
| tokens (cl100k_base) | 1582 | 1752 | 1428 |
| characters | 5392 | 6081 | 4178 |
| non-blank lines | 169 | 207 | 112 |
