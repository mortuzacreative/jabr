# Token benchmark: Python vs Jabr

Ten small programs, each written idiomatically in Python 3.12 (with type hints) and in Jabr.
Each pair prints the same output (checked by `verify.py`).

Tokens counted with tiktoken `o200k_base` (GPT-4o family). Claude's tokenizer isn't public,
so treat these as a close proxy, not exact Claude numbers.

| Program | Python tokens | Jabr tokens | Saved | Python lines | Jabr lines |
|---|---|---|---|---|---|
| 01_users | 111 | 97 | 13% | 15 | 10 |
| 02_fizzbuzz | 78 | 74 | 5% | 10 | 7 |
| 03_word_count | 69 | 104 | -51% | 6 | 10 |
| 04_shapes | 114 | 87 | 24% | 17 | 7 |
| 05_bank | 127 | 88 | 31% | 15 | 8 |
| 06_errors | 92 | 116 | -26% | 13 | 10 |
| 07_fib | 43 | 40 | 7% | 3 | 3 |
| 08_orders | 219 | 201 | 8% | 22 | 13 |
| 09_grades | 90 | 72 | 20% | 7 | 4 |
| 10_palindrome | 75 | 75 | 0% | 6 | 6 |
| **Total** | **1018** | **954** | **6%** | 114 | 78 |

## Totals by measure

| Measure | Python | Jabr | Saved |
|---|---|---|---|
| tokens (o200k_base) | 1018 | 954 | 6% |
| tokens (cl100k_base) | 1015 | 947 | 7% |
| characters | 3466 | 2800 | 19% |
| non-blank lines | 114 | 78 | 32% |
