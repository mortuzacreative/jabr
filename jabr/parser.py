"""Recursive-descent parser: tokens -> AST.

Expression precedence, lowest to highest:
    lambda  (x -> e)
    with    (rec with f: v)
    or, and, not
    comparison  (== != < <= > >= in)    -- not chainable
    pipe    (a | f b c   means  f(a, b, c))
    + -
    * / %
    unary -
    postfix (call, .field, [index], ?)
"""

from .errors import JabrError
from .lexer import Lexer, describe
from .nodes import (
    Assign, Attr, Binary, Block, Call, FnDef, For, If, Index, Jump, Lambda, Let, ListLit,
    Lit, MapLit, Match, Module, Name, Param, PBind, PCtor, PGuard, Pipe, PList, PLit, PTuple, PWild,
    Return, Str, TestDef, TFn, TList, TMap, TName, TOpt, TResult, Try, TTuple,
    TupleLit, TypeDef, Unary, Use, While, With,
)

CMP_OPS = ("==", "!=", "<", "<=", ">", ">=")
ASSIGN_OPS = ("=", "+=", "-=", "*=", "/=")


def parse_source(src):
    toks = Lexer(src).tokenize()
    return Parser(toks, src).parse_module()


class Parser:
    def __init__(self, toks, src):
        self.t = toks
        self.i = 0
        self.src = src

    # ---------- token helpers ----------

    def peek(self, k=0):
        return self.t[min(self.i + k, len(self.t) - 1)]

    def at(self, kind, value=None):
        return self.peek().is_(kind, value)

    def at_op(self, v):
        return self.at("OP", v)

    def at_kw(self, v):
        return self.at("KW", v)

    def advance(self):
        tok = self.t[self.i]
        if self.i < len(self.t) - 1:
            self.i += 1
        return tok

    def accept(self, kind, value=None):
        return self.advance() if self.at(kind, value) else None

    def prev(self):
        return self.t[self.i - 1] if self.i > 0 else None

    def error(self, msg, tok=None, fix=None, code="E0201"):
        tok = tok or self.peek()
        raise JabrError(msg, tok.line, tok.col, code, fix=fix)

    def expect(self, kind, value=None, what=None):
        if self.at(kind, value):
            return self.advance()
        want = what or (f"'{value}'" if value else kind.lower())
        self.error(f"expected {want}, found {describe(self.peek())}")

    def text_from(self, start_tok):
        return self.src[start_tok.pos:self.prev().end].strip()

    def at_block_start(self):
        return self.at("NEWLINE") and self.peek(1).kind == "INDENT"

    def end_line(self):
        if self.at("EOF") or self.at("DEDENT"):
            return
        if self.accept("NEWLINE"):
            return
        p = self.prev()
        if p is not None and p.kind == "DEDENT":
            return
        tok = self.peek()
        fix = None
        if tok.is_("OP", "|"):
            fix = "`||` is written `or` in Jabr"
        elif tok.is_("OP", "!"):
            fix = "`!x` is written `not x` in Jabr"
        self.error(f"expected end of line, found {describe(tok)}", fix=fix)

    # ---------- module and items ----------

    def parse_module(self):
        items = []
        while self.accept("NEWLINE"):
            pass
        while not self.at("EOF"):
            items.append(self.parse_top())
            self.end_line()
        return Module(items)

    def parse_top(self):
        pub = bool(self.accept("KW", "pub"))
        if self.at_kw("fn"):
            return self.parse_fn(pub)
        if self.at_kw("type"):
            return self.parse_typedef(pub)
        if pub:
            self.error("`pub` can only be used before `fn` or `type`")
        if self.at_kw("test"):
            return self.parse_test()
        if self.at_kw("use"):
            return self.parse_use()
        return self.parse_stmt()

    def parse_fn(self, pub):
        tok = self.expect("KW", "fn")
        name = self.expect("IDENT", what="a function name").value
        self.expect("OP", "(")
        params = []
        while not self.at_op(")"):
            p = self.expect("IDENT", what="a parameter name")
            if not self.at_op(":"):
                self.error(f"parameter '{p.value}' needs a type",
                           fix=f"write `{p.value}: int` (or whichever type it is)")
            self.advance()
            params.append(Param(p.value, self.parse_type(), p.line, p.col))
            if self.accept("OP", "="):
                start = self.peek()
                e = self.parse_expr()
                params[-1].default = (e, self.text_from(start))
            elif len(params) > 1 and params[-2].default is not None:
                self.error(f"parameter '{p.value}' needs a default value, because the one before it has one",
                           fix=f"put '{p.value}' before the parameters with a default value")
            if not self.accept("OP", ","):
                break
        self.expect("OP", ")")
        ret = self.parse_type() if self.accept("OP", "->") else None
        effects = []
        if self.accept("KW", "uses"):
            while True:
                effects.append(self.expect("IDENT", what="an effect name (fs, net, io, db)").value)
                if not self.accept("OP", ","):
                    break
        requires, ensures = [], []
        if self.accept("OP", "="):
            body = self.parse_rhs()
        elif self.at_block_start():
            self.advance()
            self.advance()
            while self.at_kw("requires") or self.at_kw("ensures"):
                target = requires if self.advance().value == "requires" else ensures
                while True:
                    start = self.peek()
                    e = self.parse_expr()
                    target.append((e, self.text_from(start)))
                    if not self.accept("OP", ","):
                        break
                self.end_line()
            if self.accept("OP", "="):
                body = self.parse_rhs()
                self.end_line()
                self.expect("DEDENT", what=f"the end of fn {name}")
            else:
                body = self.parse_block_body(tok)
        else:
            self.error(f"expected '=' or an indented body for fn {name}, found {describe(self.peek())}")
        return FnDef(name, params, ret, effects, requires, ensures, body, pub, tok.line, tok.col)

    def parse_typedef(self, pub):
        tok = self.expect("KW", "type")
        nt = self.expect("IDENT", what="a type name")
        if not nt.value[0].isupper():
            self.error("type names start with a capital letter", nt,
                       fix=f"rename it to {nt.value[0].upper() + nt.value[1:]}")
        name = nt.value
        self.expect("OP", "=")
        if self.at_block_start():
            self.advance()
            self.advance()
            variants = []
            while not self.accept("DEDENT"):
                if self.at("EOF"):
                    break
                variants.append(self.parse_variant())
                self.end_line()
            return TypeDef(name, "sum", None, variants, None, None, pub, tok.line, tok.col)
        if self.accept("OP", "{"):
            fields = []
            while not self.at_op("}"):
                f = self.expect("IDENT", what="a field name")
                self.expect("OP", ":")
                fields.append((f.value, self.parse_type()))
                if not self.accept("OP", ","):
                    break
            self.expect("OP", "}")
            return TypeDef(name, "record", fields, None, None, None, pub, tok.line, tok.col)
        if self.at("IDENT") and self.peek().value[0].isupper():
            variants = [self.parse_variant()]
            while self.accept("OP", "|"):
                variants.append(self.parse_variant())
            return TypeDef(name, "sum", None, variants, None, None, pub, tok.line, tok.col)
        base = self.parse_type()
        refine = None
        if self.accept("KW", "where"):
            start = self.peek()
            e = self.parse_expr()
            refine = (e, self.text_from(start))
        return TypeDef(name, "alias", None, None, base, refine, pub, tok.line, tok.col)

    def parse_variant(self):
        v = self.expect("IDENT", what="a variant name")
        if not v.value[0].isupper():
            self.error("variant names start with a capital letter", v)
        fields = []
        if self.accept("OP", "("):
            while not self.at_op(")"):
                f = self.expect("IDENT", what="a field name")
                self.expect("OP", ":", what="':' and a type (variant fields need names, like `r: float`)")
                fields.append((f.value, self.parse_type()))
                if not self.accept("OP", ","):
                    break
            self.expect("OP", ")")
        return (v.value, fields)

    def parse_test(self):
        tok = self.expect("KW", "test")
        name = self.expect("STR", what="a test name in quotes")
        if len(name.value) != 1 or not isinstance(name.value[0], str):
            self.error("test names can't contain {interpolation}", name)
        body = self.parse_block()
        return TestDef(name.value[0], body, tok.line, tok.col)

    def parse_use(self):
        tok = self.expect("KW", "use")
        path = [self.expect("IDENT", what="a module name").value]
        while self.accept("OP", "."):
            path.append(self.expect("IDENT", what="a module name").value)
        names = None
        if self.accept("OP", "("):
            names = []
            while not self.at_op(")"):
                names.append(self.expect("IDENT", what="a name to import").value)
                if not self.accept("OP", ","):
                    break
            self.expect("OP", ")")
        return Use(path, names, tok.line, tok.col)

    # ---------- blocks and statements ----------

    def parse_rhs(self):
        """Expression after `=`; it may start on the next, indented line."""
        if self.at_block_start():
            self.advance()
            self.advance()
            e = self.parse_expr()
            self.end_line()
            self.expect("DEDENT", what="the end of the expression (only one expression is allowed after `=`)")
            return e
        return self.parse_expr()

    def parse_block(self):
        tok = self.peek()
        if not self.at_block_start():
            self.error(f"expected an indented block, found {describe(tok)}")
        self.advance()
        self.advance()
        return self.parse_block_body(tok)

    def parse_block_body(self, tok):
        stmts = []
        while not self.accept("DEDENT"):
            if self.at("EOF"):
                break
            stmts.append(self.parse_stmt())
            self.end_line()
        return Block(stmts, tok.line, tok.col)

    def parse_expr_or_block(self):
        if self.at_block_start():
            return self.parse_block()
        if self.at_kw("return") or self.at_kw("break") or self.at_kw("continue"):
            s = self.parse_stmt()  # `if done then break`, `_ -> return 0`
            return Block([s], s.line, s.col)
        return self.parse_expr()

    def parse_stmt(self):
        tok = self.peek()
        if self.at_kw("let") or self.at_kw("var"):
            mutable = self.advance().value == "var"
            pat = self.parse_pattern()
            if not isinstance(pat, (PBind, PTuple, PWild)):
                self.error("expected a lowercase name after let/var", tok)
            ann = self.parse_type() if self.accept("OP", ":") else None
            self.expect("OP", "=")
            return Let(pat, mutable, ann, self.parse_rhs(), tok.line, tok.col)
        if self.at_kw("for"):
            self.advance()
            pat = self.parse_pattern()
            self.expect("KW", "in")
            it = self.parse_expr()
            return For(pat, it, self.parse_block(), tok.line, tok.col)
        if self.at_kw("while"):
            self.advance()
            cond = self.parse_expr()
            return While(cond, self.parse_block(), tok.line, tok.col)
        if self.at_kw("break") or self.at_kw("continue"):
            return Jump(self.advance().value, tok.line, tok.col)
        if self.at_kw("return"):
            self.advance()
            value = None
            if not (self.at("NEWLINE") or self.at("DEDENT") or self.at("EOF") or self.at_kw("else")):
                value = self.parse_expr()
            return Return(value, tok.line, tok.col)
        e = self.parse_expr()
        if self.at("OP") and self.peek().value in ASSIGN_OPS:
            op = self.advance()
            if not isinstance(e, (Name, Index, Attr)):
                self.error("you can only assign to a variable, a list item or a field", op)
            return Assign(e, op.value, self.parse_rhs(), op.line, op.col)
        return e

    # ---------- types ----------

    def parse_type(self):
        t = self.parse_type_postfix()
        if self.accept("OP", "!"):
            t = TResult(t, self.parse_type_postfix(), t.line, t.col)
        if self.at_op("->"):
            self.advance()
            params = t.items if isinstance(t, TTuple) else [t]
            return TFn(params, self.parse_type(), t.line, t.col)
        return t

    def parse_type_postfix(self):
        t = self.parse_type_atom()
        while self.at_op("?"):
            self.advance()
            t = TOpt(t, t.line, t.col)
        return t

    def parse_type_atom(self):
        tok = self.peek()
        if self.at("IDENT") or self.at_kw("none"):
            self.advance()
            return TName(tok.value, tok.line, tok.col)
        if self.accept("OP", "["):
            e = self.parse_type()
            self.expect("OP", "]")
            return TList(e, tok.line, tok.col)
        if self.accept("OP", "{"):
            k = self.parse_type()
            self.expect("OP", ":")
            v = self.parse_type()
            self.expect("OP", "}")
            return TMap(k, v, tok.line, tok.col)
        if self.accept("OP", "("):
            if self.accept("OP", ")"):
                return TTuple([], tok.line, tok.col)
            items = [self.parse_type()]
            comma = False
            while self.accept("OP", ","):
                comma = True
                if self.at_op(")"):
                    break
                items.append(self.parse_type())
            self.expect("OP", ")")
            if len(items) == 1 and not comma:
                return items[0]
            return TTuple(items, tok.line, tok.col)
        self.error(f"expected a type, found {describe(tok)}")

    # ---------- patterns ----------

    def parse_pattern(self):
        tok = self.peek()
        if self.at("IDENT"):
            self.advance()
            if tok.value == "_":
                return PWild(tok.line, tok.col)
            if tok.value[0].isupper():
                args = []
                if self.accept("OP", "("):
                    while not self.at_op(")"):
                        args.append(self.parse_pattern())
                        if not self.accept("OP", ","):
                            break
                    self.expect("OP", ")")
                return PCtor(tok.value, args, tok.line, tok.col)
            return PBind(tok.value, tok.line, tok.col)
        if tok.kind in ("INT", "FLOAT"):
            self.advance()
            return PLit(tok.value, tok.line, tok.col)
        if tok.kind == "STR":
            self.advance()
            if len(tok.value) != 1 or not isinstance(tok.value[0], str):
                self.error("patterns can't contain {interpolation}", tok)
            return PLit(tok.value[0], tok.line, tok.col)
        if self.at_op("-"):
            self.advance()
            n = self.peek()
            if n.kind not in ("INT", "FLOAT"):
                self.error("expected a number after '-' in pattern")
            self.advance()
            return PLit(-n.value, tok.line, tok.col)
        if self.at_kw("true") or self.at_kw("false"):
            self.advance()
            return PLit(tok.value == "true", tok.line, tok.col)
        if self.at_kw("none"):
            self.advance()
            return PLit(None, tok.line, tok.col)
        if self.accept("OP", "("):
            items = []
            while not self.at_op(")"):
                items.append(self.parse_pattern())
                if not self.accept("OP", ","):
                    break
            self.expect("OP", ")")
            return PTuple(items, tok.line, tok.col)
        if self.accept("OP", "["):
            items, rest = [], None
            while not self.at_op("]"):
                if self.at_op(".") and self.peek(1).is_("OP", "."):
                    self.advance()
                    self.advance()
                    rest = self.advance().value if self.at("IDENT") else "_"
                    if not self.at_op("]"):
                        self.error("`..rest` must be the last thing in a list pattern")
                    break
                items.append(self.parse_pattern())
                if not self.accept("OP", ","):
                    break
            self.expect("OP", "]")
            return PList(items, rest, tok.line, tok.col)
        self.error(f"expected a pattern, found {describe(tok)}")

    # ---------- expressions ----------

    def tok_at(self, j):
        return self.t[min(j, len(self.t) - 1)]

    def lambda_paren_ahead(self):
        """At '(' : is this `(a, b) -> ...`?"""
        j = self.i + 1
        if self.tok_at(j).is_("OP", ")"):
            return self.tok_at(j + 1).is_("OP", "->")
        while True:
            if self.tok_at(j).kind != "IDENT":
                return False
            j += 1
            if self.tok_at(j).is_("OP", ","):
                j += 1
                continue
            if self.tok_at(j).is_("OP", ")"):
                return self.tok_at(j + 1).is_("OP", "->")
            return False

    def parse_expr(self):
        if self.at("IDENT") and self.peek(1).is_("OP", "->"):
            tok = self.advance()
            self.advance()
            return Lambda([tok.value], self.parse_lambda_body(), tok.line, tok.col)
        if self.at_op("(") and self.lambda_paren_ahead():
            return self.parse_paren_lambda()
        return self.parse_with()

    def parse_lambda_body(self):
        if self.at_block_start():
            return self.parse_block()
        return self.parse_expr()

    def parse_paren_lambda(self):
        tok = self.advance()
        params = []
        while not self.at_op(")"):
            params.append(self.expect("IDENT").value)
            if not self.accept("OP", ","):
                break
        self.expect("OP", ")")
        self.expect("OP", "->")
        return Lambda(params, self.parse_lambda_body(), tok.line, tok.col)

    def parse_with(self):
        e = self.parse_or()
        while self.at_kw("with"):
            tok = self.advance()
            updates = []
            while True:
                f = self.expect("IDENT", what="a field name after `with`")
                self.expect("OP", ":")
                updates.append((f.value, self.parse_or()))
                if self.at_op(",") and self.peek(1).kind == "IDENT" and self.peek(2).is_("OP", ":"):
                    self.advance()
                    continue
                break
            e = With(e, updates, tok.line, tok.col)
        return e

    def parse_or(self):
        e = self.parse_and()
        while self.at_kw("or"):
            tok = self.advance()
            e = Binary("or", e, self.parse_and(), tok.line, tok.col)
        return e

    def parse_and(self):
        e = self.parse_not()
        while self.at_kw("and"):
            tok = self.advance()
            e = Binary("and", e, self.parse_not(), tok.line, tok.col)
        return e

    def parse_not(self):
        if self.at_kw("not"):
            tok = self.advance()
            return Unary("not", self.parse_not(), tok.line, tok.col)
        return self.parse_cmp()

    def at_cmp(self):
        return (self.at("OP") and self.peek().value in CMP_OPS) or self.at_kw("in")

    def parse_cmp(self):
        e = self.parse_pipe()
        if self.at_cmp():
            tok = self.advance()
            e = Binary(tok.value, e, self.parse_pipe(), tok.line, tok.col)
            if self.at_cmp():
                self.error("comparisons can't be chained", fix="write `a < b and b < c`")
        return e

    def starts_atom(self):
        tk = self.peek()
        if tk.kind in ("INT", "FLOAT", "STR", "IDENT"):
            return True
        if tk.kind == "KW" and tk.value in ("true", "false", "none", "not"):
            return True
        return tk.kind == "OP" and tk.value in ("(", "[", "{", ".")

    def parse_pipe(self):
        e = self.parse_add()
        while self.at_op("|"):
            tok = self.advance()
            fn = self.parse_pipe_fn()
            args = []
            while self.starts_atom():
                args.append(self.parse_pipe_arg())
            e = Pipe(e, fn, args, tok.line, tok.col)
        return e

    def parse_pipe_fn(self):
        tok = self.peek()
        if self.at_kw("where"):
            self.advance()
            return Name("where", tok.line, tok.col)
        if self.at("IDENT"):
            self.advance()
            e = Name(tok.value, tok.line, tok.col)
            # `mod.fn` only when the dot touches the name; `map .email` is a shorthand argument
            while self.at_op(".") and self.peek(1).kind == "IDENT" and self.peek().pos == self.prev().end:
                d = self.advance()
                e = Attr(e, self.advance().value, d.line, d.col)
            return e
        if self.at_op("("):
            return self.parse_primary()
        fix = "`||` is written `or` in Jabr" if tok.is_("OP", "|") else "write `value | function args`"
        self.error(f"expected a function name after '|', found {describe(tok)}", fix=fix)

    def parse_pipe_arg(self):
        if self.at_kw("not"):
            tok = self.advance()
            inner = self.parse_pipe_arg()
            if isinstance(inner, Lambda):
                return Lambda(inner.params, Unary("not", inner.body, tok.line, tok.col), tok.line, tok.col)
            return Unary("not", inner, tok.line, tok.col)
        # in `xs | reduce 0 (f)`, `0 (f)` is two arguments: a call needs `(` touching the name
        return self.postfix_loop(self.parse_primary(), tight=True)

    def parse_add(self):
        e = self.parse_mul()
        while (self.at_op("+") or self.at_op("-")) and not self.after_block():
            tok = self.advance()
            e = Binary(tok.value, e, self.parse_mul(), tok.line, tok.col)
        return e

    def parse_mul(self):
        e = self.parse_unary()
        while self.at_op("*") or self.at_op("/") or self.at_op("%"):
            tok = self.advance()
            e = Binary(tok.value, e, self.parse_unary(), tok.line, tok.col)
        return e

    def parse_unary(self):
        if self.at_op("-"):
            tok = self.advance()
            operand = self.parse_unary()
            if isinstance(operand, Lit) and type(operand.value) in (int, float):
                return Lit(-operand.value, tok.line, tok.col)
            return Unary("-", operand, tok.line, tok.col)
        if self.at_op("!"):
            self.error("`!x` is written `not x` in Jabr")
        return self.parse_postfix()

    def parse_postfix(self):
        return self.postfix_loop(self.parse_primary())

    def after_block(self):
        """Did a block just end? Then a line that starts with `(`, `[` or `-` is a new one, and
        doesn't go on with the `if` or `match` before it."""
        p = self.prev()
        return p is not None and p.kind == "DEDENT"

    def postfix_loop(self, e, tight=False):
        while True:
            tok = self.peek()
            if self.after_block():
                return e
            if tight and (self.at_op("(") or self.at_op("[")) and tok.pos != self.prev().end:
                return e
            if self.at_op("("):
                self.advance()
                args, kwargs = self.parse_args()
                e = Call(e, args, kwargs, tok.line, tok.col)
            elif self.at_op("."):
                self.advance()
                n = self.peek()
                if n.kind not in ("IDENT", "INT"):
                    self.error(f"expected a field name after '.', found {describe(n)}")
                self.advance()
                e = Attr(e, n.value, n.line, n.col)
            elif self.at_op("["):
                self.advance()
                idx = self.parse_expr()
                self.expect("OP", "]")
                e = Index(e, idx, tok.line, tok.col)
            elif self.at_op("?"):
                self.advance()
                e = Try(e, tok.line, tok.col)
            else:
                return e

    def parse_args(self):
        args, kwargs = [], []
        while not self.at_op(")"):
            if self.at("IDENT") and self.peek(1).is_("OP", ":"):
                n = self.advance()
                self.advance()
                kwargs.append((n.value, self.parse_expr()))
            else:
                if kwargs:
                    self.error("positional arguments must come before named ones")
                args.append(self.parse_expr())
            if not self.accept("OP", ","):
                break
        self.expect("OP", ")")
        return args, kwargs

    def parse_primary(self):
        tok = self.peek()
        k, v = tok.kind, tok.value
        if k in ("INT", "FLOAT"):
            self.advance()
            return Lit(v, tok.line, tok.col)
        if k == "STR":
            self.advance()
            return self.make_str(tok)
        if k == "IDENT":
            self.advance()
            return Name(v, tok.line, tok.col)
        if k == "KW":
            if v in ("true", "false"):
                self.advance()
                return Lit(v == "true", tok.line, tok.col)
            if v == "none":
                self.advance()
                return Lit(None, tok.line, tok.col)
            if v == "if":
                return self.parse_if()
            if v == "match":
                return self.parse_match()
            if v == "where" and self.peek(1).is_("OP", "("):
                self.advance()
                return Name("where", tok.line, tok.col)
        if k == "OP":
            if v == "(":
                if self.lambda_paren_ahead():
                    return self.parse_paren_lambda()
                self.advance()
                if self.accept("OP", ")"):
                    return TupleLit([], tok.line, tok.col)
                first = self.parse_expr()
                if self.accept("OP", ")"):
                    return first
                items = [first]
                while self.accept("OP", ","):
                    if self.at_op(")"):
                        break
                    items.append(self.parse_expr())
                self.expect("OP", ")")
                return TupleLit(items, tok.line, tok.col)
            if v == "[":
                self.advance()
                items = []
                while not self.at_op("]"):
                    items.append(self.parse_expr())
                    if not self.accept("OP", ","):
                        break
                self.expect("OP", "]")
                return ListLit(items, tok.line, tok.col)
            if v == "{":
                self.advance()
                pairs = []
                while not self.at_op("}"):
                    key = self.parse_expr()
                    self.expect("OP", ":")
                    pairs.append((key, self.parse_expr()))
                    if not self.accept("OP", ","):
                        break
                self.expect("OP", "}")
                return MapLit(pairs, tok.line, tok.col)
            if v == ".":  # field shorthand: .email.lower  ==  it -> it.email.lower
                self.advance()
                n = self.peek()
                if n.kind not in ("IDENT", "INT"):
                    self.error(f"expected a field name after '.', found {describe(n)}")
                self.advance()
                body = self.postfix_loop(Attr(Name("__it", tok.line, tok.col), n.value, n.line, n.col))
                return Lambda(["__it"], body, tok.line, tok.col)
        self.error(f"expected an expression, found {describe(tok)}")

    def make_str(self, tok):
        parts = tok.value
        if all(isinstance(p, str) for p in parts):
            return Lit("".join(parts), tok.line, tok.col)
        out = []
        for p in parts:
            if isinstance(p, str):
                out.append(p)
                continue
            src, line, col = p
            sub = Parser(Lexer(src, line, col, expr_mode=True).tokenize(), src)
            e = sub.parse_expr()
            if not sub.at("EOF"):
                sub.error(f"unexpected {describe(sub.peek())} inside {{}} in a string")
            out.append(e)
        return Str(out, tok.line, tok.col)

    def parse_if(self):
        tok = self.expect("KW", "if")
        cond = self.parse_expr()
        if self.accept("KW", "then"):
            then = self.parse_expr_or_block()
        elif self.at_block_start():
            then = self.parse_block()
        else:
            self.error(f"expected `then` or an indented block after the if condition, found {describe(self.peek())}")
        else_ = None
        if self.at("NEWLINE") and self.peek(1).is_("KW", "else"):
            self.advance()
        if self.accept("KW", "else"):
            if self.at_kw("if"):
                else_ = self.parse_if()
            else:
                else_ = self.parse_expr_or_block()
        return If(cond, then, else_, tok.line, tok.col)

    def parse_match(self):
        tok = self.expect("KW", "match")
        subject = self.parse_expr()
        if not self.at_block_start():
            self.error("expected the match arms on the following indented lines")
        self.advance()
        self.advance()
        arms = []
        while not self.accept("DEDENT"):
            if self.at("EOF"):
                break
            pat = self.parse_pattern()
            if self.at_kw("if"):
                tok_if = self.advance()
                pat = PGuard(pat, self.parse_with(), tok_if.line, tok_if.col)
            self.expect("OP", "->", what="'->' after the pattern")
            arms.append((pat, self.parse_expr_or_block()))
            self.end_line()
        return Match(subject, arms, tok.line, tok.col)
