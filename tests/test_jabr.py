"""Tests for the Jabr prototype interpreter. Run: python -m unittest discover tests"""

import glob
import io
import json
import os
import subprocess
import sys
import tempfile
import textwrap
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT)

from jabr.errors import JabrError  # noqa: E402
from jabr.interp import Interp  # noqa: E402


def load(src, file="<test>"):
    interp = Interp(out=io.StringIO())
    m = interp.load_main(textwrap.dedent(src), file)
    if interp.static_errors:
        raise interp.static_errors[0]
    return interp, m


def run(src):
    interp, m = load(src)
    interp.run_main(m)
    return interp.out.getvalue()


def error_of(src):
    try:
        run(src)
    except JabrError as e:
        return e
    raise AssertionError("expected a Jabr error, but the program ran")


def cli(*args, cwd=ROOT):
    env = dict(os.environ, PYTHONPATH=ROOT)
    return subprocess.run([sys.executable, "-m", "jabr", *args], capture_output=True,
                          text=True, encoding="utf-8", cwd=cwd, env=env)


class Basics(unittest.TestCase):
    def test_arithmetic(self):
        self.assertEqual(run("print(1 + 2 * 3, 7 / 2, div(7, 2), 7 % 3, -2 * 3)"), "7 3.5 3 1 -6\n")

    def test_interpolation_with_nested_string(self):
        # {{n: n}} is a map literal inside the interpolation braces
        self.assertEqual(run('let n = 3\nprint("n={n}, s={"a" + "b"}, m={{n: n}}, \\{literal\\}")'),
                         "n=3, s=ab, m={3: 3}, {literal}\n")

    def test_multiline_pipe(self):
        src = """
        let xs = [3, 1, 2]
          | sort
          | map (x -> x * 10)
        print(xs)
        """
        self.assertEqual(run(src), "[10, 20, 30]\n")

    def test_if_forms(self):
        src = """
        fn grade(score: int) -> str
          if score >= 90 then "A"
          else if score >= 75 then "B"
          else "C"

        fn sign(x: int) -> str
          if x > 0
            return "positive"
          else if x < 0
            return "negative"
          "zero"

        print(grade(95), grade(80), grade(10), sign(5), sign(-1), sign(0))
        """
        self.assertEqual(run(src), "A B C positive negative zero\n")

    def test_match_literals_and_wildcard(self):
        src = """
        fn name(n: int) -> str =
          match n
            0 -> "zero"
            1 -> "one"
            _ -> "many"
        print(name(0), name(1), name(7))
        """
        self.assertEqual(run(src), "zero one many\n")

    def test_value_semantics(self):
        src = """
        var xs = [1, 2, 3]
        let ys = xs
        xs[0] = 9
        print(xs, ys)
        """
        self.assertEqual(run(src), "[9, 2, 3] [1, 2, 3]\n")

    def test_field_assign_and_with(self):
        src = """
        type P = {x: int, y: int}
        var p = P(1, 2)
        p.x = 5
        let q = p with y: 7
        print(p, q)
        """
        self.assertEqual(run(src), "P(x: 5, y: 2) P(x: 5, y: 7)\n")

    def test_tuples_maps_and_loops(self):
        src = """
        let (a, b) = (1, "two")
        let ages = {"ada": 36, "bob": 25}
        for (name, age) in ages
          print("{name} {age}")
        print(a, b, get(ages, "cy"), ages["ada"], keys(ages))
        var i = 0
        while i < 3
          i += 1
        print(i)
        """
        self.assertEqual(run(src), "ada 36\nbob 25\n1 two none 36 [\"ada\", \"bob\"]\n3\n")

    def test_dot_calls_any_function(self):
        src = """
        fn double(x: int) -> int = x * 2
        print("a,b".split(","), [1, 2, 3].len, 5.double, "Hi".lower)
        """
        self.assertEqual(run(src), '["a", "b"] 3 10 hi\n')

    def test_named_arguments(self):
        src = """
        type User = {name: str, age: int}
        fn label(u: User, prefix: str) -> str = "{prefix}{u.name}"
        print(label(prefix: "@", u: User(age: 3, name: "ada")))
        """
        self.assertEqual(run(src), "@ada\n")

    def test_reduce_with_two_param_lambda(self):
        self.assertEqual(run("print([1, 2, 3] | reduce 0 ((acc, x) -> acc + x))"), "6\n")

    def test_group_by(self):
        self.assertEqual(run('print(["ant", "bee", "ape"] | group_by (w -> w.chars | first))'),
                         '{"a": ["ant", "ape"], "b": ["bee"]}\n')

    def test_count_by_and_desc_sorts(self):
        src = """
        let words = ["b", "a", "b", "c", "a", "b"]
        print(words | count_by)
        print(words | count_by | items | sort_desc_by .1)
        print(["ant", "bee", "ape"] | count_by (w -> w.chars | first))
        print([3, 1, 2] | sort_desc, [("x", 1), ("y", 1)] | sort_desc_by .1)
        """
        self.assertEqual(run(src),
                         '{"b": 3, "a": 2, "c": 1}\n'
                         '[("b", 3), ("a", 2), ("c", 1)]\n'
                         '{"a": 2, "b": 1}\n'
                         '[3, 2, 1] [("x", 1), ("y", 1)]\n')

    def test_is_digits_and_letters(self):
        self.assertEqual(run('print("80".is_digits, "8x".is_digits, "".is_digits, "abc".is_letters, "a1".is_letters)'),
                         "true false false true false\n")

    def test_optional_propagation(self):
        src = """
        fn first_doubled(xs: [int]) -> int? =
          first(xs)? * 2
        print(first_doubled([4, 5]), first_doubled([]))
        """
        self.assertEqual(run(src), "8 none\n")


class Errors(unittest.TestCase):
    def check(self, src, code, fix_part=None):
        e = error_of(src)
        self.assertEqual(e.code, code, e.format())
        if fix_part:
            self.assertIn(fix_part, e.fix or "", e.format())
        return e

    def test_requires(self):
        e = self.check("""
        fn take(n: int, have: int) -> int
          requires n <= have
          = have - n
        take(5, 3)
        """, "E0301")
        self.assertEqual(e.extra["values"], {"n": "5", "have": "3"})
        self.assertEqual(e.line, 5)

    def test_missing_result_type(self):
        e = self.check("""
        fn f() = 3
        print(f())
        """, "E0401", "`-> int`")
        self.assertEqual(e.line, 2)

    def test_if_without_else_is_optional(self):
        self.check("""
        let x = if 1 > 0 then 1
        print(x + 1)
        """, "E0403", "unwrap_or")

    def test_ensures(self):
        self.check("""
        fn inc(x: int) -> int
          ensures result > x
          = x - 1
        inc(1)
        """, "E0302")

    def test_refinement(self):
        self.check("""
        type Pos = int where it > 0
        fn f(n: Pos) -> int = n
        f(-1)
        """, "E0303")

    def test_argument_type(self):
        self.check('fn f(n: int) -> int = n\nf("3")', "E0401")

    def test_return_type(self):
        self.check('fn f(n: int) -> str = n\nf(3)', "E0401")

    def test_unknown_type_is_static(self):
        self.check("fn f(n: Intt) -> int = 1", "E0404")
        self.check("fn f(n: int) -> int\n  let x: Intt = n\n  1", "E0404")

    def test_break_outside_a_loop(self):
        self.check("break", "E0714")
        self.check("fn f(x: int) -> int\n  continue\n  x", "E0714")
        self.check("for x in [1]\n  let f = y -> if y == x then break else y", "E0714", "a lambda is a function")
        self.check("while (if true then break else true)\n  print(1)", "E0714")

    def test_type_letters(self):
        self.check("fn f(x: int) -> a = panic(1)", "E0404")
        self.check("fn f(x: a) -> a\n  let y: b = x\n  x", "E0404")
        self.check("type T = {v: a}", "E0404")
        self.check("let x: a = 1", "E0404")
        self.check("fn f(x: a) -> a = 5", "E0401")
        self.check("fn f(x: a, y: a) -> bool = x < y", "E0402")
        self.check("fn f(x: a) -> a = x + x", "E0403")
        self.check("fn f(x: a) -> a = -x", "E0403")
        self.check("fn f(x: n) -> n = x / 2", "E0401")
        self.check("fn f(x: n) -> n = x * 1.5", "E0401")
        self.check('fn f(x: n) -> n = x\nf("a")', "E0401")
        self.check('fn f(x: a, y: a) -> a = x\nf(1, "a")', "E0401")
        self.check('fn f(x: a) -> a = x\nlet s: str = f(1)', "E0401")
        self.check("fn f(x: a) -> {a: int} = to_map([(x, 1)])\nf([1])", "E0412")

    def test_static_effect_check(self):
        self.check('fn greet(name: str) -> none = print("hi {name}")', "E0501", "uses io")

    def test_dynamic_effect_check_through_lambda(self):
        self.check("""
        fn apply(f: int -> none) -> none = f(1)
        apply(x -> print(x))
        """, "E0501")

    def test_unknown_effect(self):
        self.check("fn f() -> int uses gpu = 1", "E0502")

    def test_hint_for_filter(self):
        self.check("print([1, 2] | filter (x -> x > 1))", "E0601", "where")

    def test_did_you_mean(self):
        self.check("let total = 1\nprint(totl)", "E0601", "total")

    def test_overflow(self):
        self.check("print(9223372036854775807 + 1)", "E0703")

    def test_compare_int_with_str(self):
        self.check('print(1 == "1")', "E0402")

    def test_add_str_and_int(self):
        self.check('print("n=" + 1)', "E0403", "interpolation")

    def test_if_needs_bool(self):
        self.check("if 1 then print(1)", "E0407")

    def test_question_mark_needs_result_return_type(self):
        self.check("""
        fn f() -> int =
          Err("bad")? + 1
        f()
        """, "E0702")

    def test_assign_to_let(self):
        self.check("let x = 1\nx = 2", "E0604", "var x")

    def test_redeclare(self):
        self.check("let x = 1\nlet x = 2", "E0603")

    def test_assign_other_kind(self):
        self.check('var x = 1\nx = "a"', "E0405")

    def test_no_match_arm(self):
        self.check("""
        type C = Red | Green
        match Green
          Red -> print("r")
        """, "E0705")

    def test_unknown_constructor_in_pattern(self):
        self.check("""
        type C = Red | Green
        match Red
          Blue -> 1
          _ -> 2
        """, "E0601")

    def test_missing_map_key(self):
        self.check('let m = {"a": 1}\nprint(m["b"])', "E0708", "get(")

    def test_missing_argument(self):
        self.check("fn f(a: int, b: int) -> int = a + b\nf(1)", "E0410")

    def test_unknown_field_in_with(self):
        self.check("type P = {x: int}\nprint(P(1) with z: 2)", "E0602")

    def test_parse_error_param_without_type(self):
        self.check("fn f(x) -> int = x", "E0201", "x: int")

    def test_double_ampersand(self):
        self.check("print(true && false)", "E0106")

    def test_tabs(self):
        self.check("fn f() -> int\n\t1", "E0102")


def static_errors(src):
    """Type-check without running anything."""
    interp = Interp(out=io.StringIO())
    interp.load_main(textwrap.dedent(src), "<test>")
    return interp.static_errors


class StaticTypes(unittest.TestCase):
    """Errors found before running, including in code that never runs."""

    def first(self, src, code, text=None):
        errs = static_errors(src)
        self.assertTrue(errs, "expected a static error")
        e = errs[0]
        self.assertEqual(e.code, code, e.format())
        if text:
            self.assertIn(text, e.msg + " " + (e.fix or ""), e.format())
        return e

    def test_branch_that_never_runs(self):
        self.first("""
        fn size(x: int) -> int =
          if x > 100 then "big" else x
        """, "E0401", "expected int, got str")

    def test_missing_match_case(self):
        self.first("""
        type Shape = Circle(r: float) | Rect(w: float, h: float) | Dot
        fn area(s: Shape) -> float =
          match s
            Circle(r) -> 3.14 * r * r
            Rect(w, h) -> w * h
        """, "E0705", "Dot")

    def test_missing_nested_result_case(self):
        self.first("""
        type E = Missing | Bad(text: str)
        fn parse(t: str) -> int ! E = if t == "" then Missing else 1
        fn show(t: str) -> str =
          match parse(t)
            Ok(n) -> "ok"
            Err(Missing) -> "missing"
        """, "E0705", "Err(Bad)")

    def test_missing_bool_case(self):
        self.first("""
        fn word(b: bool) -> str =
          match b
            true -> "yes"
        """, "E0705", "false")

    def test_field_typo(self):
        self.first("""
        type User = {name: str, email: str}
        fn mail(u: User) -> str = u.emial
        """, "E0602", "email")

    def test_optional_used_as_value(self):
        self.first("fn f(xs: [int]) -> int = first(xs) * 2", "E0403", "might be none")

    def test_lambda_parameter_type_is_inferred(self):
        self.first("fn f(xs: [int]) -> [str] = xs | map (x -> x.lower)", "E0401", "argument 1 of lower")

    def test_pipeline_result_type(self):
        self.first("fn f(xs: [int]) -> [str] = xs | map (x -> x * 2)", "E0401", "expected [str], got [int]")

    def test_field_not_in_every_variant(self):
        self.first("""
        type Shape = Circle(r: float) | Rect(w: float, h: float)
        fn radius(s: Shape) -> float = s.r
        """, "E0602", "Rect")

    def test_unknown_name_in_unused_function(self):
        self.first("fn never_called() -> int = undefined_thing + 1", "E0601")

    def test_question_mark_at_top_level(self):
        self.first('let text = read_file("x")?', "E0702")

    def test_if_without_else(self):
        self.first("fn f(x: int) -> int = if x > 0 then 1", "E0401", "add an `else`")

    def test_pattern_of_wrong_type(self):
        self.first("""
        fn f(n: int) -> str =
          match n
            "one" -> "1"
            _ -> "?"
        """, "E0704")

    def test_constructor_from_other_type(self):
        self.first("""
        type Color = Red | Green
        type Size = Small | Big
        fn f(c: Color) -> int =
          match c
            Small -> 1
            _ -> 2
        """, "E0704", "Size")

    def test_match_narrows_optional_after_none_arm(self):
        errs = static_errors("""
        fn label(xs: [str]) -> str =
          match first(xs)
            none -> "empty"
            x -> x.upper
        """)
        self.assertEqual(errs, [], "\\n".join(e.format() for e in errs))

    def test_mixed_list(self):
        self.first('let xs = [1, "a"]', "E0401")

    def test_no_overload_matches(self):
        self.first("fn f() -> int? = get(5, 1)", "E0401", "no form of get")

    def test_reports_several_errors(self):
        errs = static_errors("""
        fn a() -> int = "x"
        fn b() -> str = 1
        fn c() -> int = nope
        """)
        self.assertEqual([e.code for e in errs], ["E0401", "E0401", "E0601"])

    def test_well_typed_program_has_no_errors(self):
        errs = static_errors("""
        type Item = {name: str, price: float, qty: int}
        type Err = Empty | TooBig(total: float)

        fn total(items: [Item]) -> float ! Err =
          if items.is_empty then Empty
          else
            let t = items | map (i -> i.price * i.qty) | sum
            if t > 1000.0 then TooBig(t) else t

        fn report(items: [Item]) -> str =
          match total(items)
            Ok(t) -> "total {t}"
            Err(Empty) -> "nothing"
            Err(TooBig(t)) -> "too big: {t}"

        fn by_letter(words: [str]) -> {str?: int} =
          words | count_by (w -> w.chars | first)

        fn longest(words: [str]) -> str? =
          words | sort_desc_by .len | first

        let sums = [1, 2, 3] | reduce 0 ((acc, x) -> acc + x)
        var names = ["b", "a"]
        names = names + ["c"]
        let pairs = names | enumerate | map (p -> "{p.0}:{p.1}")
        """)
        self.assertEqual(errs, [], "\n".join(e.format() for e in errs))

    def test_every_builtin_has_a_signature(self):
        from jabr.stdlib import BUILTINS
        from jabr.typecheck import SIGS
        missing = [b.name for b in BUILTINS if b.name not in SIGS and b.name != "print"]
        self.assertEqual(missing, [])


from jabr.prove import available as z3_available  # noqa: E402

ACCOUNT = """
type Pos = int where it > 0
type Account = {owner: str, balance: int}

fn withdraw(acct: Account, amt: Pos) -> Account
  requires amt <= acct.balance
  ensures result.balance == acct.balance - amt
  = acct with balance: acct.balance - amt
"""


@unittest.skipUnless(z3_available(), "z3-solver is not installed")
class Proofs(unittest.TestCase):
    """Contracts proven or refuted with Z3 before running."""

    def proofs(self, src):
        interp = Interp(out=io.StringIO())
        m = interp.load_main(textwrap.dedent(src), "<test>")
        return interp, m

    def statuses(self, src):
        _, m = self.proofs(src)
        return [status for _, status, _ in m.proofs]

    def test_correct_ensures_is_proven_and_not_rechecked(self):
        interp, m = self.proofs(ACCOUNT)
        self.assertEqual(self.statuses(ACCOUNT), ["proven"])
        withdraw = m.env.vars["withdraw"].d
        self.assertTrue(withdraw.proven)

    def test_wrong_ensures_gets_a_counterexample(self):
        errs = static_errors(ACCOUNT + """
fn fee(acct: Account, amt: Pos) -> Account
  requires amt + 1 <= acct.balance
  ensures result.balance == acct.balance - amt - 1
  = acct with balance: acct.balance - amt - 2
""")
        self.assertEqual([e.code for e in errs], ["E0302"])
        self.assertIn("result", errs[0].extra["values"])

    def test_unchecked_call_fails_and_checked_call_is_proven(self):
        errs = static_errors(ACCOUNT + """
fn pay(acct: Account, bill: Pos) -> Account = withdraw(acct, bill)

fn pay_safely(acct: Account, bill: Pos) -> Account =
  if bill <= acct.balance then withdraw(acct, bill) else acct

fn pay_or_skip(acct: Account, bill: Pos) -> Account
  if bill > acct.balance
    return acct
  withdraw(acct, bill)
""")
        self.assertEqual([(e.code, e.line) for e in errs], [("E0301", 10)])  # only `pay`

    def test_uses_earlier_results_to_refute_a_call(self):
        errs = static_errors(ACCOUNT + """
let a = Account("ada", 100)
let b = withdraw(a, 30)
withdraw(b, 500)
""")
        self.assertEqual(errs[0].code, "E0301")
        # after a call, only what withdraw's `ensures` promises is known: the balance, not the owner
        self.assertEqual(errs[0].extra["values"]["acct"], "Account(owner: ?, balance: 70)")

    def test_refinement_literal(self):
        errs = static_errors(ACCOUNT + 'withdraw(Account("x", 10), -5)\n')
        self.assertEqual(errs[0].code, "E0303")

    def test_record_field_refinement(self):
        errs = static_errors("type Pos = int where it > 0\ntype Item = {qty: Pos}\nlet i = Item(0)\n")
        self.assertEqual(errs[0].code, "E0303")

    def test_undecidable_cases_stay_at_runtime(self):
        src = ACCOUNT + """
fn first_withdraw(accts: [Account]) -> int =
  match first(accts)
    none -> 0
    a -> withdraw(a, 1).balance
"""
        self.assertEqual(static_errors(src), [])
        self.assertIn("runtime", self.statuses(src))

    def test_prove_command(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "p.jabr")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(textwrap.dedent(ACCOUNT) + 'withdraw(Account("x", 10), 4)\n')
            r = cli("prove", path, "--json")
            data = json.loads(r.stdout)
            self.assertEqual((data["proven"], data["fails"], data["runtime"]), (3, 0, 0), r.stdout)


class Modules(unittest.TestCase):
    def test_use(self):
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "lib.jabr"), "w", encoding="utf-8") as fh:
                fh.write("pub fn double(x: int) -> int = x * 2\nfn hidden() -> int = 1\n"
                         "pub type Shape = Dot | Line(len: int)\n")
            main = os.path.join(d, "main.jabr")
            with open(main, "w", encoding="utf-8") as fh:
                fh.write("use lib\nuse lib (double, Shape)\n"
                         "print(double(2), lib.double(3), Line(4))\n")
            r = cli("run", main)
            self.assertEqual(r.stdout, "4 6 Line(len: 4)\n", r.stderr)
            with open(main, "w", encoding="utf-8") as fh:
                fh.write("use lib (hidden)\n")
            r = cli("run", main)
            self.assertIn("E0608", r.stderr)

    def test_error_while_importing_names_the_module(self):
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "lib.jabr"), "w", encoding="utf-8") as fh:
                fh.write("let xs = [1]\nlet bad = xs[5]\n")
            main = os.path.join(d, "main.jabr")
            with open(main, "w", encoding="utf-8") as fh:
                fh.write('use lib\nprint("not printed")\n')
            r = cli("run", main, "--json")
            e = json.loads(r.stdout)["errors"][0]
            self.assertEqual((e["code"], os.path.basename(e["file"]), e["line"]), ("E0708", "lib.jabr", 2))


class Cli(unittest.TestCase):
    def test_examples_run_and_pass(self):
        for path in sorted(glob.glob(os.path.join(ROOT, "examples", "*.jabr"))):
            with self.subTest(example=os.path.basename(path)):
                r = cli("run", path)
                self.assertEqual(r.returncode, 0, r.stderr)
                r = cli("test", path)
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_check_json(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "bad.jabr")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write('fn greet() -> none = print("hi")\n')
            r = cli("check", path, "--json")
            data = json.loads(r.stdout)
            self.assertFalse(data["ok"])
            self.assertEqual(data["errors"][0]["code"], "E0501")
            self.assertIn("uses io", data["errors"][0]["fix"])

    def test_check_finds_type_errors_without_running(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "t.jabr")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write('print("this must not print")\nfn unused(x: int) -> str = x + 1\n')
            r = cli("run", path, "--json")
            self.assertNotIn("must not print", r.stdout)
            data = json.loads(r.stdout)
            self.assertEqual(data["errors"][0]["code"], "E0401")

    def test_failing_test_shows_both_sides(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "t.jabr")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write('test "math"\n  1 + 1 == 3\n')
            r = cli("test", path, "--json")
            data = json.loads(r.stdout)
            self.assertEqual(data["failed"], 1)
            self.assertEqual(data["tests"][0]["error"]["msg"], "expected 3, got 2")

    def test_deep_recursion_and_stack_overflow(self):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "deep.jabr")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write("fn down(n: int) -> int = if n == 0 then 0 else down(n - 1)\n"
                         "print(down(2500))\n"
                         "fn forever(n: int) -> int = forever(n + 1)\n"
                         "forever(0)\n")
            r = cli("run", path)
            self.assertEqual(r.stdout, "0\n", r.stderr)
            self.assertIn("E0711", r.stderr)



class Stdlib(unittest.TestCase):
    def run_src(self, src, *args):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "t.jabr")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(src)
            return cli("run", path, *args)

    def test_args_and_env(self):
        r = self.run_src("fn main() -> none uses io\n  print(args(), env(\"JABR_NOT_SET_X\"))\n", "a", "b c")
        self.assertEqual(r.stdout, '["a", "b c"] none\n', r.stderr)

    def test_json_round_trip_and_errors(self):
        r = self.run_src(
            'let j = unwrap(parse_json("[1, 2.5, \\"x\\", \\{\\"k\\": null\\}]"))\n'
            "print(to_json(j), parse_json(\"[1,\"))\n")
        self.assertEqual(r.stdout, '[1,2.5,"x",{"k":null}] Err(BadJson(msg: "expected a value", pos: 3))\n', r.stderr)

    def test_files(self):
        with tempfile.TemporaryDirectory() as d:
            f = os.path.join(d, "x.txt").replace("\\", "/")
            r = self.run_src(
                "fn main() -> none uses fs, io\n"
                f'  print(write_file("{f}", "a"), append_file("{f}", "b"), read_file("{f}"), file_exists("{f}"))\n'
                f'  print(list_dir("{d.replace(chr(92), "/")}"))\n')
            self.assertEqual(r.stdout, 'Ok(none) Ok(none) Ok("ab") true\nOk(["x.txt"])\n', r.stderr)

    def test_http_needs_net(self):
        r = self.run_src('fn get() -> str ! HttpErr = http_get("http://127.0.0.1:1/")\n')
        self.assertIn("E0501", r.stderr)


class Props(unittest.TestCase):
    """`jabr test` checks contracts with random inputs (jabr/props.py)."""

    def run_test(self, src):
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "t.jabr")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(src)
            r = cli("test", path, "--json")
            return json.loads(r.stdout)

    def test_broken_ensures_gives_a_shrunk_counterexample(self):
        data = self.run_test(
            "type Shape = Circle(r: float) | Rect(w: float, h: float)\n"
            "fn area(s: Shape) -> float\n"
            "  ensures result >= 0.0\n"
            "  = match s\n"
            "    Circle(r) -> 3.14 * r * r\n"
            "    Rect(w, h) -> w * h\n")
        self.assertEqual(data["failed"], 1)
        e = data["tests"][0]["error"]
        self.assertEqual(e["code"], "E0302")
        self.assertEqual(e["input"], {"s": "Rect(w: 1.0, h: -1.0)"})
        self.assertEqual(e["result"], "-1.0")

    def test_crash_on_an_allowed_input_fails(self):
        data = self.run_test("fn per(total: int, n: int) -> int\n  ensures result <= total\n  = total % n\n")
        e = data["tests"][0]["error"]
        self.assertEqual((e["code"], e["input"]), ("E0707", {"total": "0", "n": "0"}))

    def test_requires_rules_inputs_out(self):
        data = self.run_test(
            "fn rem(a: int, b: int) -> int\n"
            "  requires b != 0\n"
            "  ensures abs(result) < abs(b)\n"
            "  = a % b\n")
        self.assertEqual(data["failed"], 0, data)

    def test_refined_return_type_is_checked(self):
        data = self.run_test(
            "type Name = str where len(it) > 0\n"
            "fn shout(s: Name) -> Name = s.upper\n"
            "fn tidy(s: str) -> Name = s.trim\n")
        names = [t["name"] for t in data["tests"]]
        self.assertTrue(names[0].startswith("contracts of fn shout ("), names)
        self.assertEqual(data["tests"][1]["error"]["input"], {"s": '""'})
        self.assertEqual(data["failed"], 1)

    def test_effects_and_function_parameters_are_skipped(self):
        data = self.run_test(
            "fn shout(s: str) -> str uses io\n  ensures len(result) >= len(s)\n  = s.upper\n"
            "fn twice(f: int -> int, x: int) -> int\n  ensures result != 7\n  = f(f(x))\n")
        self.assertEqual(data["tests"], [])

    def test_runs_are_repeatable(self):
        src = "fn avg(xs: [float]) -> float\n  ensures result <= 100.0\n  = (xs | sum) / 2.0\n"
        a, b = self.run_test(src), self.run_test(src)
        for data in (a, b):
            for t in data["tests"]:
                t.get("error", {}).pop("file", None)  # each run has its own temp folder
        self.assertEqual(a, b)
        self.assertEqual(a["failed"], 1)


if __name__ == "__main__":
    unittest.main()
