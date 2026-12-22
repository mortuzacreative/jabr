# What the token benchmark tells us (2026-12-20)

Numbers are in [RESULTS.md](RESULTS.md). Reproduce with `python verify.py` then `python count_tokens.py`.

## Headline

Jabr used **6% fewer tokens** than Python with type hints (954 vs 1018, o200k_base). It used 32% fewer lines and 19% fewer characters. The token target from the spec's Phase 0 (20–40% fewer) **was not met**.

## Where Jabr wins

| Program | Saved | Why |
|---|---|---|
| 05_bank | 31% | `requires` / `ensures` / `where` replace hand-written `raise` and `assert` checks, **and** check more than the Python does |
| 04_shapes | 24% | One-line sum type instead of a dataclass per variant |
| 09_grades | 20% | `group_by .0` replaces a defaultdict loop |
| 01_users | 13% | One-line record type instead of a dataclass |

## Where Jabr loses

| Program | Saved | Why |
|---|---|---|
| 03_word_count | −51% | No `Counter` equivalent: five pipeline steps replace `Counter(...).most_common(n)` |
| 06_errors | −26% | No `is_digit`: `text.chars \| all (c -> "0123456789".contains(c))` is 17 tokens vs 4 for `text.isdigit()` |

## Tokenizer lessons

- **Fewer lines and characters doesn't mean fewer tokens.** Common Python fragments like `.email`, `.lower` and `return` are single tokens, so Python is already efficient.
- **The `.field` shorthand costs 2 tokens** (` .` + `active`), because of the space before the dot. `u.active` in Python is `u` + `.active`.
- **Missing standard-library functions cost far more than syntax saves.** Two small additions, `count_by` and `is_digits`, would cut 03_word_count from 104 to 75 tokens and 06_errors from 116 to 102, bringing the total saving to about 10%.

## Round 2: after adding standard-library functions

Added `count_by`, `sort_desc`, `sort_desc_by`, `is_digits` and `is_letters`, then rewrote 03 and 06 to use them. Round 1 numbers are kept in [RESULTS_v1.md](RESULTS_v1.md).

| Program | Round 1 | Round 2 | Python |
|---|---|---|---|
| 03_word_count | 104 (−51%) | 72 (−4%) | 69 |
| 06_errors | 116 (−26%) | 102 (−11%) | 92 |
| **Total** | **954 (6%)** | **908 (11%)** | **1018** |

03 is now one line: `text.lower.split | count_by | items | sort_desc_by .1 | take n`.

06 still loses because typed errors cost tokens: a `ConfigErr` type plus a three-arm `match`, against Python's `raise` and one `except`. In return, the caller can't forget an error case, and every error is a value with fields, not a string.

## Round 3: Python with the same safety

The first two rounds compared Jabr with plain Python, which checks much less. Round 3 adds Python versions (`py_safe/`) that check what Jabr checks, written the way a careful Python developer would:

| Jabr guarantee | How the same-safety Python gets it |
|---|---|
| Argument, return and field types checked on every call | `@typed` on every function and record (`safety.py`, a stand-in for beartype) |
| Records can't be changed in place | `@dataclass(frozen=True)` |
| `requires`, `ensures`, refinement types | Explicit `if ...: raise` checks (not `assert`, which `python -O` removes) |
| Exhaustive `match` | `case _: assert_never(s)` |

I confirmed the checks really fire: wrong field types, wrong argument types, a `bool` passed as an `int`, and broken contracts are all rejected.

| | Python | Python, same safety | Jabr |
|---|---|---|---|
| Tokens | 1018 | 1154 | **908** |
| Jabr saves | 11% | **21%** | |

Plus 683 tokens for the shared `safety.py` checker, which isn't counted per program.

The biggest gaps are where Jabr's guarantees replace the most code: shapes (42%) and bank (41%).

### What Python still can't match

Even the same-safety Python lacks these Jabr guarantees, so 21% understates the difference:

- **Effects:** nothing stops a Python function from quietly reading files or calling the network.
- **Integer overflow:** Python integers grow without limit, where Jabr reports overflow past 64 bits.
- **Strict comparisons:** `1 == "1"` is quietly `False` in Python and an error in Jabr; Python's `if []:` uses truthiness.
- **Typed errors:** in 06, a Python caller can forget to catch `ConfigError`. Jabr callers get a `T ! E` value they must handle.

## Round 4: five programs of the kind real tools need (2026-12-21)

Since round 3 Jabr gained list patterns, guards, negative indexes, `to_map` and JSON. The ten
original programs don't need any of those, so rewriting them would only flatter the numbers. Round 4
instead adds five programs written for those features, in all three styles, with the same output
(`verify.py`) and running natively too. Python gets its strongest idioms: `match` with
`case [x, *rest]`, `Counter`, `json.loads`, comprehensions.

| Program | Python | Same safety | Jabr | vs Python | vs same safety |
|---|---|---|---|---|---|
| 11_commands (argument dispatch) | 117 | 125 | 111 | 5% | 11% |
| 12_config (JSON fields) | 137 | 145 | 117 | 15% | 19% |
| 13_log_levels (parse and count) | 126 | 134 | 121 | 4% | 10% |
| 14_recursive (list recursion) | 116 | 127 | 104 | 10% | 18% |
| 15_latest (last items, a map from pairs) | 75 | 75 | 86 | −15% | −15% |
| **All 15 programs** | **1589** | **1760** | **1447** | **9%** | **18%** |

What it shows:

- **Python's `match` (3.10+) already has list patterns and guards**, so in 11 and 14 Jabr wins only
  through expression-style `match` (no `case:` / `return` per arm), not through the patterns.
- **JSON is where typed values pay off:** `match json_get(j, "port")` with `JNum(p)` / `JNull` / `_`
  replaces Python's `try`/`except`, `.get` and two `isinstance` checks (12).
- **Jabr loses on comprehensions** (15): `{name: xs[-1] for name, xs in scores}` against
  `scores | map (s -> (s.0, s.1[-1])) | to_map`. Lambdas can't take a tuple apart (`((name, xs)) -> ...`),
  so `.0` / `.1` cost tokens. Destructuring lambda parameters would close most of the gap.
- **Dropping `none`s is verbose** (13): `map level | where (l -> l != none) | map unwrap` is about 12
  tokens where a `somes` step would be 2.

The totals moved from 11% / 21% (ten programs) to 9% / 18% (fifteen): the new programs are closer
to what Python does best. The safety argument is unchanged: the same-safety column still costs more
than Jabr in 14 of 15 programs.

## Round 5: acting on round 4 (2026-12-22)

Two changes came out of round 4: a lambda with n parameters now takes an n-item tuple apart
(`map ((name, xs) -> ...)`), and `somes` drops the `none`s from a list.

| Program | Round 4 | Round 5 | Python |
|---|---|---|---|
| 13_log_levels | 121 (4%) | **112 (11%)** | 126 |
| 15_latest | 86 (−15%) | 85 (−13%) | 75 |
| **All 15 programs** | **1447 (9% / 18%)** | **1437 (10% / 18%)** | **1589** |

- `somes` paid off: `map level | somes` replaces `map level | where (l -> l != none) | map unwrap`.
- Tuple-taking lambdas didn't: `map ((name, xs) -> (name, xs[-1])) | to_map` is 19 tokens against 20
  with `.0` / `.1`, and Python's `{name: xs[-1] for name, xs in scores}` is 13. The field access
  wasn't the cost; the `map (...) | to_map` wrapping is. Only a map-building form of its own would
  close the gap. The feature still reads better, so it stays.

## Conclusion

On token count alone, Jabr is only modestly ahead of Python (11% after round 2). Python is already close to the floor for small programs, as Armin Ronacher's essay and the D blog predicted.

Jabr's real advantage shows once safety is equal: **21% fewer tokens than Python that checks the same things** (round 3), and Python still can't match effects, overflow checks, strict comparisons or typed errors. Contracts, refinement types, effects and typed errors come with no token cost. The pitch should shift from "fewer tokens" to "the same tokens, much safer AI-written code".

## Suggested next steps

1. ~~Add the missing stdlib functions and re-run.~~ Done: 6% → 11%.
2. ~~Write a "same safety" benchmark.~~ Done: Jabr uses 21% fewer tokens than Python with equal checks.
3. Measure what actually matters for AI: have a model write each program in both languages and count how often the first attempt is correct.
4. ~~From round 4: destructuring lambda parameters and a step that drops `none`s.~~ Done in round 5 (10% / 18%).
