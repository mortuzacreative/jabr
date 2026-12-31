//! Recursive-descent parser: tokens to syntax tree. Mirrors jabr/parser.py.

use std::rc::Rc;

use crate::ast::*;
use crate::error::JabrError;
use crate::lexer::{describe, Lexer, RawPart, Tk, Token};

type R<T> = Result<T, JabrError>;

const CMP_OPS: [&str; 6] = ["==", "!=", "<", "<=", ">", ">="];
const ASSIGN_OPS: [&str; 5] = ["=", "+=", "-=", "*=", "/="];

pub fn parse_source(src: &str) -> R<Vec<Item>> {
    let toks = Lexer::new(src, 1, 1, false).tokenize()?;
    Parser::new(toks, src).parse_module()
}

/// Parse a type written as text, e.g. a builtin signature "([a], a -> b) -> [b]".
pub fn parse_type_text(src: &str) -> R<TypeExpr> {
    let toks = Lexer::new(src, 1, 1, false).tokenize()?;
    Parser::new(toks, src).parse_type()
}

fn upper_first(s: &str) -> bool {
    s.chars().next().map_or(false, |c| c.is_uppercase())
}

pub struct Parser {
    t: Vec<Token>,
    i: usize,
    src: Vec<char>,
}

impl Parser {
    pub fn new(t: Vec<Token>, src: &str) -> Self {
        let src = src.replace("\r\n", "\n").replace('\r', "\n");
        Parser { t, i: 0, src: src.chars().collect() }
    }

    /// Source text from a token's start to the end of the previous token (for contract messages).
    fn text_from(&self, start: usize) -> String {
        let end = self.prev().map_or(start, |t| t.end).max(start).min(self.src.len());
        self.src[start.min(end)..end].iter().collect::<String>().trim().to_string()
    }

    // ---------- token helpers ----------

    fn peek(&self, k: usize) -> &Token {
        &self.t[(self.i + k).min(self.t.len() - 1)]
    }
    fn at_op(&self, v: &str) -> bool {
        self.peek(0).is_op(v)
    }
    fn at_kw(&self, v: &str) -> bool {
        self.peek(0).is_kw(v)
    }
    fn at_ident(&self) -> bool {
        matches!(self.peek(0).tk, Tk::Ident(_))
    }
    fn at_nl(&self) -> bool {
        matches!(self.peek(0).tk, Tk::Newline)
    }
    fn at_dedent(&self) -> bool {
        matches!(self.peek(0).tk, Tk::Dedent)
    }
    fn at_eof(&self) -> bool {
        matches!(self.peek(0).tk, Tk::Eof)
    }
    fn advance(&mut self) -> Token {
        let tok = self.t[self.i].clone();
        if self.i < self.t.len() - 1 {
            self.i += 1;
        }
        tok
    }
    fn accept_op(&mut self, v: &str) -> bool {
        if self.at_op(v) {
            self.advance();
            true
        } else {
            false
        }
    }
    fn accept_kw(&mut self, v: &str) -> bool {
        if self.at_kw(v) {
            self.advance();
            true
        } else {
            false
        }
    }
    fn accept_dedent(&mut self) -> bool {
        if self.at_dedent() {
            self.advance();
            true
        } else {
            false
        }
    }
    fn prev(&self) -> Option<&Token> {
        if self.i > 0 {
            Some(&self.t[self.i - 1])
        } else {
            None
        }
    }
    fn err_at(&self, msg: impl Into<String>, tok: &Token, fix: Option<String>) -> JabrError {
        JabrError::new(msg, tok.line, tok.col, "E0201").with_fix(fix)
    }
    fn err_here(&self, msg: impl Into<String>, fix: Option<String>) -> JabrError {
        let t = self.peek(0).clone();
        self.err_at(msg, &t, fix)
    }
    fn expected(&self, want: &str) -> JabrError {
        self.err_here(format!("expected {}, found {}", want, describe(self.peek(0))), None)
    }
    fn expect_op(&mut self, v: &str, what: Option<&str>) -> R<Token> {
        if self.at_op(v) {
            return Ok(self.advance());
        }
        Err(self.expected(&what.map(|s| s.to_string()).unwrap_or_else(|| format!("'{}'", v))))
    }
    fn expect_kw(&mut self, v: &str) -> R<Token> {
        if self.at_kw(v) {
            return Ok(self.advance());
        }
        Err(self.expected(&format!("'{}'", v)))
    }
    fn expect_ident(&mut self, what: Option<&str>) -> R<(String, Token)> {
        if let Tk::Ident(s) = &self.peek(0).tk {
            let s = s.clone();
            return Ok((s, self.advance()));
        }
        Err(self.expected(what.unwrap_or("ident")))
    }
    fn expect_dedent(&mut self, what: &str) -> R<()> {
        if self.accept_dedent() {
            return Ok(());
        }
        Err(self.expected(what))
    }
    fn at_block_start(&self) -> bool {
        self.at_nl() && matches!(self.peek(1).tk, Tk::Indent)
    }
    fn end_line(&mut self) -> R<()> {
        if self.at_eof() || self.at_dedent() {
            return Ok(());
        }
        if self.at_nl() {
            self.advance();
            return Ok(());
        }
        if let Some(p) = self.prev() {
            if matches!(p.tk, Tk::Dedent) {
                return Ok(());
            }
        }
        let tok = self.peek(0).clone();
        let fix = if tok.is_op("|") {
            Some("`||` is written `or` in Jabr".to_string())
        } else if tok.is_op("!") {
            Some("`!x` is written `not x` in Jabr".to_string())
        } else {
            None
        };
        Err(self.err_at(format!("expected end of line, found {}", describe(&tok)), &tok, fix))
    }

    // ---------- module and items ----------

    pub fn parse_module(&mut self) -> R<Vec<Item>> {
        let mut items = vec![];
        while self.at_nl() {
            self.advance();
        }
        while !self.at_eof() {
            items.push(self.parse_top()?);
            self.end_line()?;
        }
        Ok(items)
    }

    fn parse_top(&mut self) -> R<Item> {
        let is_pub = self.accept_kw("pub");
        if self.at_kw("fn") {
            return Ok(Item::Fn(Rc::new(self.parse_fn(is_pub)?)));
        }
        if self.at_kw("type") {
            return Ok(Item::Type(Rc::new(self.parse_typedef(is_pub)?)));
        }
        if is_pub {
            return Err(self.err_here("`pub` can only be used before `fn` or `type`", None));
        }
        if self.at_kw("test") {
            return Ok(Item::Test(Rc::new(self.parse_test()?)));
        }
        if self.at_kw("use") {
            return Ok(Item::Use(Rc::new(self.parse_use()?)));
        }
        Ok(Item::Stmt(Rc::new(self.parse_stmt()?)))
    }

    fn parse_fn(&mut self, is_pub: bool) -> R<FnDef> {
        let tok = self.expect_kw("fn")?;
        let (name, _) = self.expect_ident(Some("a function name"))?;
        self.expect_op("(", None)?;
        let mut params = vec![];
        while !self.at_op(")") {
            let (pname, ptok) = self.expect_ident(Some("a parameter name"))?;
            if !self.at_op(":") {
                return Err(self.err_here(
                    format!("parameter '{}' needs a type", pname),
                    Some(format!("write `{}: int` (or whichever type it is)", pname)),
                ));
            }
            self.advance();
            let ty = self.parse_type()?;
            let mut default = None;
            if self.accept_op("=") {
                let start = self.peek(0).pos;
                let e = self.parse_expr()?;
                default = Some((e, self.text_from(start)));
            } else if params.last().is_some_and(|p: &Param| p.default.is_some()) {
                return Err(self.err_here(
                    format!("parameter '{}' needs a default value, because the one before it has one", pname),
                    Some(format!("put '{}' before the parameters with a default value", pname)),
                ));
            }
            params.push(Param { name: pname, ty, line: ptok.line, col: ptok.col, default });
            if !self.accept_op(",") {
                break;
            }
        }
        self.expect_op(")", None)?;
        let ret = if self.accept_op("->") { Some(self.parse_type()?) } else { None };
        let mut effects = vec![];
        if self.accept_kw("uses") {
            loop {
                effects.push(self.expect_ident(Some("an effect name (fs, net, io, db)"))?.0);
                if !self.accept_op(",") {
                    break;
                }
            }
        }
        let (mut requires, mut ensures) = (vec![], vec![]);
        let body;
        if self.accept_op("=") {
            body = self.parse_rhs()?;
        } else if self.at_block_start() {
            self.advance();
            self.advance();
            while self.at_kw("requires") || self.at_kw("ensures") {
                let is_req = self.advance().is_kw("requires");
                loop {
                    let start = self.peek(0).pos;
                    let e = self.parse_expr()?;
                    let text = self.text_from(start);
                    if is_req {
                        requires.push((e, text));
                    } else {
                        ensures.push((e, text));
                    }
                    if !self.accept_op(",") {
                        break;
                    }
                }
                self.end_line()?;
            }
            if self.accept_op("=") {
                body = self.parse_rhs()?;
                self.end_line()?;
                self.expect_dedent(&format!("the end of fn {}", name))?;
            } else {
                body = self.parse_block_body(&tok)?;
            }
        } else {
            return Err(self.err_here(
                format!("expected '=' or an indented body for fn {}, found {}", name, describe(self.peek(0))),
                None,
            ));
        }
        Ok(FnDef { name, params, ret, effects, requires, ensures, body, is_pub, line: tok.line, col: tok.col, inst: String::new() })
    }

    fn parse_typedef(&mut self, is_pub: bool) -> R<TypeDef> {
        let tok = self.expect_kw("type")?;
        let (name, nt) = self.expect_ident(Some("a type name"))?;
        if !upper_first(&name) {
            let mut fixed: String = name.chars().next().unwrap().to_uppercase().collect();
            fixed.push_str(&name.chars().skip(1).collect::<String>());
            return Err(self.err_at("type names start with a capital letter", &nt, Some(format!("rename it to {}", fixed))));
        }
        self.expect_op("=", None)?;
        let mk = |kind| TypeDef { name: name.clone(), kind, is_pub, line: tok.line, col: tok.col };
        if self.at_block_start() {
            self.advance();
            self.advance();
            let mut variants = vec![];
            while !self.accept_dedent() {
                if self.at_eof() {
                    break;
                }
                variants.push(self.parse_variant()?);
                self.end_line()?;
            }
            return Ok(mk(TypeDefKind::Sum(variants)));
        }
        if self.accept_op("{") {
            let mut fields = vec![];
            while !self.at_op("}") {
                let (f, _) = self.expect_ident(Some("a field name"))?;
                self.expect_op(":", None)?;
                fields.push((f, self.parse_type()?));
                if !self.accept_op(",") {
                    break;
                }
            }
            self.expect_op("}", None)?;
            return Ok(mk(TypeDefKind::Record(fields)));
        }
        if let Tk::Ident(s) = &self.peek(0).tk {
            if upper_first(s) {
                let mut variants = vec![self.parse_variant()?];
                while self.accept_op("|") {
                    variants.push(self.parse_variant()?);
                }
                return Ok(mk(TypeDefKind::Sum(variants)));
            }
        }
        let base = self.parse_type()?;
        let refine = if self.accept_kw("where") {
            let start = self.peek(0).pos;
            let e = self.parse_expr()?;
            Some((e, self.text_from(start)))
        } else {
            None
        };
        Ok(mk(TypeDefKind::Alias(base, refine)))
    }

    fn parse_variant(&mut self) -> R<(String, Vec<(String, TypeExpr)>)> {
        let (v, vt) = self.expect_ident(Some("a variant name"))?;
        if !upper_first(&v) {
            return Err(self.err_at("variant names start with a capital letter", &vt, None));
        }
        let mut fields = vec![];
        if self.accept_op("(") {
            while !self.at_op(")") {
                let (f, _) = self.expect_ident(Some("a field name"))?;
                self.expect_op(":", Some("':' and a type (variant fields need names, like `r: float`)"))?;
                fields.push((f, self.parse_type()?));
                if !self.accept_op(",") {
                    break;
                }
            }
            self.expect_op(")", None)?;
        }
        Ok((v, fields))
    }

    fn parse_test(&mut self) -> R<TestDef> {
        let tok = self.expect_kw("test")?;
        let name_tok = self.peek(0).clone();
        let parts = match &name_tok.tk {
            Tk::Str(parts) => parts.clone(),
            _ => return Err(self.expected("a test name in quotes")),
        };
        self.advance();
        let name = match parts.as_slice() {
            [RawPart::Text(s)] => s.clone(),
            _ => return Err(self.err_at("test names can't contain {interpolation}", &name_tok, None)),
        };
        let body = self.parse_block()?;
        Ok(TestDef { name, body, line: tok.line, col: tok.col })
    }

    fn parse_use(&mut self) -> R<Use> {
        let tok = self.expect_kw("use")?;
        let mut path = vec![self.expect_ident(Some("a module name"))?.0];
        while self.accept_op(".") {
            path.push(self.expect_ident(Some("a module name"))?.0);
        }
        let mut names = None;
        if self.accept_op("(") {
            let mut ns = vec![];
            while !self.at_op(")") {
                ns.push(self.expect_ident(Some("a name to import"))?.0);
                if !self.accept_op(",") {
                    break;
                }
            }
            self.expect_op(")", None)?;
            names = Some(ns);
        }
        Ok(Use { path, names, line: tok.line, col: tok.col })
    }

    // ---------- blocks and statements ----------

    fn parse_rhs(&mut self) -> R<Expr> {
        if self.at_block_start() {
            self.advance();
            self.advance();
            let e = self.parse_expr()?;
            self.end_line()?;
            self.expect_dedent("the end of the expression (only one expression is allowed after `=`)")?;
            return Ok(e);
        }
        self.parse_expr()
    }

    fn parse_block(&mut self) -> R<Expr> {
        let tok = self.peek(0).clone();
        if !self.at_block_start() {
            return Err(self.err_at(format!("expected an indented block, found {}", describe(&tok)), &tok, None));
        }
        self.advance();
        self.advance();
        self.parse_block_body(&tok)
    }

    fn parse_block_body(&mut self, tok: &Token) -> R<Expr> {
        let mut stmts = vec![];
        while !self.accept_dedent() {
            if self.at_eof() {
                break;
            }
            stmts.push(self.parse_stmt()?);
            self.end_line()?;
        }
        Ok(Expr::new(E::Block(stmts), tok.line, tok.col))
    }

    fn parse_expr_or_block(&mut self) -> R<Expr> {
        if self.at_block_start() {
            return self.parse_block();
        }
        if self.at_kw("return") || self.at_kw("break") || self.at_kw("continue") {
            let s = self.parse_stmt()?; // `if done then break`, `_ -> return 0`
            let (line, col) = (s.line, s.col);
            return Ok(Expr::new(E::Block(vec![s]), line, col));
        }
        self.parse_expr()
    }

    fn parse_stmt(&mut self) -> R<Expr> {
        let tok = self.peek(0).clone();
        if self.at_kw("let") || self.at_kw("var") {
            let mutable = self.advance().is_kw("var");
            let pat = self.parse_pattern()?;
            if !matches!(pat.k, P::Bind(_) | P::Tuple(_) | P::Wild) {
                return Err(self.err_at("expected a lowercase name after let/var", &tok, None));
            }
            let ann = if self.accept_op(":") { Some(self.parse_type()?) } else { None };
            self.expect_op("=", None)?;
            let value = self.parse_rhs()?;
            return Ok(Expr::new(E::Let(pat, mutable, ann, Box::new(value)), tok.line, tok.col));
        }
        if self.at_kw("for") {
            self.advance();
            let pat = self.parse_pattern()?;
            self.expect_kw("in")?;
            let it = self.parse_expr()?;
            let body = self.parse_block()?;
            return Ok(Expr::new(E::For(pat, Box::new(it), Box::new(body)), tok.line, tok.col));
        }
        if self.at_kw("while") {
            self.advance();
            let cond = self.parse_expr()?;
            let body = self.parse_block()?;
            return Ok(Expr::new(E::While(Box::new(cond), Box::new(body)), tok.line, tok.col));
        }
        if self.at_kw("break") || self.at_kw("continue") {
            let k = if self.advance().is_kw("break") { E::Break } else { E::Continue };
            return Ok(Expr::new(k, tok.line, tok.col));
        }
        if self.at_kw("return") {
            self.advance();
            let mut value = None;
            if !(self.at_nl() || self.at_dedent() || self.at_eof() || self.at_kw("else")) {
                value = Some(Box::new(self.parse_expr()?));
            }
            return Ok(Expr::new(E::Return(value), tok.line, tok.col));
        }
        let e = self.parse_expr()?;
        if let Tk::Op(o) = &self.peek(0).tk {
            if ASSIGN_OPS.contains(&o.as_str()) {
                let op = self.advance();
                let Tk::Op(opv) = op.tk.clone() else { unreachable!() };
                if !matches!(e.k, E::Name(_) | E::Index(..) | E::Attr(..)) {
                    return Err(self.err_at("you can only assign to a variable, a list item or a field", &op, None));
                }
                let value = self.parse_rhs()?;
                return Ok(Expr::new(E::Assign(Box::new(e), opv, Box::new(value)), op.line, op.col));
            }
        }
        Ok(e)
    }

    // ---------- types ----------

    pub fn parse_type(&mut self) -> R<TypeExpr> {
        let mut t = self.parse_type_postfix()?;
        if self.accept_op("!") {
            let err = self.parse_type_postfix()?;
            let (l, c) = (t.line, t.col);
            t = TypeExpr { k: T::Res(Box::new(t), Box::new(err)), line: l, col: c };
        }
        if self.at_op("->") {
            self.advance();
            let (l, c) = (t.line, t.col);
            let params = match t.k {
                T::Tuple(items) => items,
                _ => vec![t],
            };
            let ret = self.parse_type()?;
            return Ok(TypeExpr { k: T::Fn(params, Box::new(ret)), line: l, col: c });
        }
        Ok(t)
    }

    fn parse_type_postfix(&mut self) -> R<TypeExpr> {
        let mut t = self.parse_type_atom()?;
        while self.at_op("?") {
            self.advance();
            let (l, c) = (t.line, t.col);
            t = TypeExpr { k: T::Opt(Box::new(t)), line: l, col: c };
        }
        Ok(t)
    }

    fn parse_type_atom(&mut self) -> R<TypeExpr> {
        let tok = self.peek(0).clone();
        let mk = |k| TypeExpr { k, line: tok.line, col: tok.col };
        if let Tk::Ident(s) = &tok.tk {
            self.advance();
            return Ok(mk(T::Name(s.clone())));
        }
        if tok.is_kw("none") {
            self.advance();
            return Ok(mk(T::Name("none".into())));
        }
        if self.accept_op("[") {
            let e = self.parse_type()?;
            self.expect_op("]", None)?;
            return Ok(mk(T::List(Box::new(e))));
        }
        if self.accept_op("{") {
            let k = self.parse_type()?;
            self.expect_op(":", None)?;
            let v = self.parse_type()?;
            self.expect_op("}", None)?;
            return Ok(mk(T::Map(Box::new(k), Box::new(v))));
        }
        if self.accept_op("(") {
            if self.accept_op(")") {
                return Ok(mk(T::Tuple(vec![])));
            }
            let mut items = vec![self.parse_type()?];
            let mut comma = false;
            while self.accept_op(",") {
                comma = true;
                if self.at_op(")") {
                    break;
                }
                items.push(self.parse_type()?);
            }
            self.expect_op(")", None)?;
            if items.len() == 1 && !comma {
                return Ok(items.pop().unwrap());
            }
            return Ok(mk(T::Tuple(items)));
        }
        Err(self.err_at(format!("expected a type, found {}", describe(&tok)), &tok, None))
    }

    // ---------- patterns ----------

    fn parse_pattern(&mut self) -> R<Pat> {
        let tok = self.peek(0).clone();
        let mk = |k| Pat { k, line: tok.line, col: tok.col };
        match &tok.tk {
            Tk::Ident(s) => {
                self.advance();
                if s == "_" {
                    return Ok(mk(P::Wild));
                }
                if upper_first(s) {
                    let mut args = vec![];
                    if self.accept_op("(") {
                        while !self.at_op(")") {
                            args.push(self.parse_pattern()?);
                            if !self.accept_op(",") {
                                break;
                            }
                        }
                        self.expect_op(")", None)?;
                    }
                    return Ok(mk(P::Ctor(s.clone(), args)));
                }
                Ok(mk(P::Bind(s.clone())))
            }
            Tk::Int(v) => {
                self.advance();
                Ok(mk(P::Lit(Lit::Int(*v))))
            }
            Tk::Float(v) => {
                self.advance();
                Ok(mk(P::Lit(Lit::Float(*v))))
            }
            Tk::Str(parts) => {
                self.advance();
                match parts.as_slice() {
                    [RawPart::Text(s)] => Ok(mk(P::Lit(Lit::Str(s.clone())))),
                    _ => Err(self.err_at("patterns can't contain {interpolation}", &tok, None)),
                }
            }
            _ if tok.is_op("-") => {
                self.advance();
                let n = self.peek(0).clone();
                let lit = match n.tk {
                    Tk::Int(v) => Lit::Int(-v),
                    Tk::Float(v) => Lit::Float(-v),
                    _ => return Err(self.err_here("expected a number after '-' in pattern", None)),
                };
                self.advance();
                Ok(mk(P::Lit(lit)))
            }
            _ if tok.is_kw("true") || tok.is_kw("false") => {
                self.advance();
                Ok(mk(P::Lit(Lit::Bool(tok.is_kw("true")))))
            }
            _ if tok.is_kw("none") => {
                self.advance();
                Ok(mk(P::Lit(Lit::None)))
            }
            _ if tok.is_op("(") => {
                self.advance();
                let mut items = vec![];
                while !self.at_op(")") {
                    items.push(self.parse_pattern()?);
                    if !self.accept_op(",") {
                        break;
                    }
                }
                self.expect_op(")", None)?;
                Ok(mk(P::Tuple(items)))
            }
            _ if tok.is_op("[") => {
                self.advance();
                let (mut items, mut rest) = (vec![], None);
                while !self.at_op("]") {
                    if self.at_op(".") && self.peek(1).is_op(".") {
                        self.advance();
                        self.advance();
                        let name = match &self.peek(0).tk {
                            Tk::Ident(n) => n.clone(),
                            _ => "_".to_string(),
                        };
                        if name != "_" || matches!(&self.peek(0).tk, Tk::Ident(_)) {
                            self.advance();
                        }
                        rest = Some(name);
                        if !self.at_op("]") {
                            return Err(self.err_here("`..rest` must be the last thing in a list pattern", None));
                        }
                        break;
                    }
                    items.push(self.parse_pattern()?);
                    if !self.accept_op(",") {
                        break;
                    }
                }
                self.expect_op("]", None)?;
                Ok(mk(P::List(items, rest)))
            }
            _ => Err(self.err_at(format!("expected a pattern, found {}", describe(&tok)), &tok, None)),
        }
    }

    // ---------- expressions ----------

    fn lambda_paren_ahead(&self) -> bool {
        let tk = |j: usize| &self.t[j.min(self.t.len() - 1)];
        let mut j = self.i + 1;
        if tk(j).is_op(")") {
            return tk(j + 1).is_op("->");
        }
        loop {
            if !matches!(tk(j).tk, Tk::Ident(_)) {
                return false;
            }
            j += 1;
            if tk(j).is_op(",") {
                j += 1;
                continue;
            }
            if tk(j).is_op(")") {
                return tk(j + 1).is_op("->");
            }
            return false;
        }
    }

    pub fn parse_expr(&mut self) -> R<Expr> {
        if self.at_ident() && self.peek(1).is_op("->") {
            let tok = self.advance();
            self.advance();
            let Tk::Ident(name) = tok.tk.clone() else { unreachable!() };
            let body = self.parse_lambda_body()?;
            return Ok(Expr::new(E::Lambda(vec![name], Box::new(body)), tok.line, tok.col));
        }
        if self.at_op("(") && self.lambda_paren_ahead() {
            return self.parse_paren_lambda();
        }
        self.parse_with()
    }

    fn parse_lambda_body(&mut self) -> R<Expr> {
        if self.at_block_start() {
            return self.parse_block();
        }
        self.parse_expr()
    }

    fn parse_paren_lambda(&mut self) -> R<Expr> {
        let tok = self.advance();
        let mut params = vec![];
        while !self.at_op(")") {
            params.push(self.expect_ident(None)?.0);
            if !self.accept_op(",") {
                break;
            }
        }
        self.expect_op(")", None)?;
        self.expect_op("->", None)?;
        let body = self.parse_lambda_body()?;
        Ok(Expr::new(E::Lambda(params, Box::new(body)), tok.line, tok.col))
    }

    fn parse_with(&mut self) -> R<Expr> {
        let mut e = self.parse_or()?;
        while self.at_kw("with") {
            let tok = self.advance();
            let mut updates = vec![];
            loop {
                let (f, _) = self.expect_ident(Some("a field name after `with`"))?;
                self.expect_op(":", None)?;
                updates.push((f, self.parse_or()?));
                if self.at_op(",") && matches!(self.peek(1).tk, Tk::Ident(_)) && self.peek(2).is_op(":") {
                    self.advance();
                    continue;
                }
                break;
            }
            e = Expr::new(E::With(Box::new(e), updates), tok.line, tok.col);
        }
        Ok(e)
    }

    fn parse_or(&mut self) -> R<Expr> {
        let mut e = self.parse_and()?;
        while self.at_kw("or") {
            let tok = self.advance();
            let r = self.parse_and()?;
            e = Expr::new(E::Binary("or".into(), Box::new(e), Box::new(r)), tok.line, tok.col);
        }
        Ok(e)
    }

    fn parse_and(&mut self) -> R<Expr> {
        let mut e = self.parse_not()?;
        while self.at_kw("and") {
            let tok = self.advance();
            let r = self.parse_not()?;
            e = Expr::new(E::Binary("and".into(), Box::new(e), Box::new(r)), tok.line, tok.col);
        }
        Ok(e)
    }

    fn parse_not(&mut self) -> R<Expr> {
        if self.at_kw("not") {
            let tok = self.advance();
            let inner = self.parse_not()?;
            return Ok(Expr::new(E::Unary("not".into(), Box::new(inner)), tok.line, tok.col));
        }
        self.parse_cmp()
    }

    fn at_cmp(&self) -> bool {
        matches!(&self.peek(0).tk, Tk::Op(o) if CMP_OPS.contains(&o.as_str())) || self.at_kw("in")
    }

    fn parse_cmp(&mut self) -> R<Expr> {
        let mut e = self.parse_pipe()?;
        if self.at_cmp() {
            let tok = self.advance();
            let op = match &tok.tk {
                Tk::Op(o) | Tk::Kw(o) => o.clone(),
                _ => unreachable!(),
            };
            let r = self.parse_pipe()?;
            e = Expr::new(E::Binary(op, Box::new(e), Box::new(r)), tok.line, tok.col);
            if self.at_cmp() {
                return Err(self.err_here("comparisons can't be chained", Some("write `a < b and b < c`".into())));
            }
        }
        Ok(e)
    }

    fn starts_atom(&self) -> bool {
        match &self.peek(0).tk {
            Tk::Int(_) | Tk::Float(_) | Tk::Str(_) | Tk::Ident(_) => true,
            Tk::Kw(k) => ["true", "false", "none", "not"].contains(&k.as_str()),
            Tk::Op(o) => ["(", "[", "{", "."].contains(&o.as_str()),
            _ => false,
        }
    }

    fn parse_pipe(&mut self) -> R<Expr> {
        let mut e = self.parse_add()?;
        while self.at_op("|") {
            let tok = self.advance();
            let f = self.parse_pipe_fn()?;
            let mut args = vec![];
            while self.starts_atom() {
                args.push(self.parse_pipe_arg()?);
            }
            e = Expr::new(E::Pipe(Box::new(e), Box::new(f), args), tok.line, tok.col);
        }
        Ok(e)
    }

    fn parse_pipe_fn(&mut self) -> R<Expr> {
        let tok = self.peek(0).clone();
        if self.at_kw("where") {
            self.advance();
            return Ok(Expr::new(E::Name("where".into()), tok.line, tok.col));
        }
        if let Tk::Ident(s) = &tok.tk {
            self.advance();
            let mut e = Expr::new(E::Name(s.clone()), tok.line, tok.col);
            // `mod.fn` only when the dot touches the name; `map .email` is a shorthand argument
            while self.at_op(".")
                && matches!(self.peek(1).tk, Tk::Ident(_))
                && self.peek(0).pos == self.prev().unwrap().end
            {
                let d = self.advance();
                let n = self.advance();
                let Tk::Ident(name) = n.tk else { unreachable!() };
                e = Expr::new(E::Attr(Box::new(e), AttrName::Field(name)), d.line, d.col);
            }
            return Ok(e);
        }
        if self.at_op("(") {
            return self.parse_primary();
        }
        let fix = if tok.is_op("|") { "`||` is written `or` in Jabr" } else { "write `value | function args`" };
        Err(self.err_at(
            format!("expected a function name after '|', found {}", describe(&tok)),
            &tok,
            Some(fix.to_string()),
        ))
    }

    fn parse_pipe_arg(&mut self) -> R<Expr> {
        if self.at_kw("not") {
            let tok = self.advance();
            let inner = self.parse_pipe_arg()?;
            if let E::Lambda(params, body) = inner.k {
                let neg = Expr::new(E::Unary("not".into(), body), tok.line, tok.col);
                return Ok(Expr::new(E::Lambda(params, Box::new(neg)), tok.line, tok.col));
            }
            return Ok(Expr::new(E::Unary("not".into(), Box::new(inner)), tok.line, tok.col));
        }
        // in `xs | reduce 0 (f)`, `0 (f)` is two arguments: a call needs `(` touching the name
        let p = self.parse_primary()?;
        self.postfix_loop(p, true)
    }

    fn parse_add(&mut self) -> R<Expr> {
        let mut e = self.parse_mul()?;
        while (self.at_op("+") || self.at_op("-")) && !self.after_block() {
            let tok = self.advance();
            let Tk::Op(op) = tok.tk.clone() else { unreachable!() };
            let r = self.parse_mul()?;
            e = Expr::new(E::Binary(op, Box::new(e), Box::new(r)), tok.line, tok.col);
        }
        Ok(e)
    }

    fn parse_mul(&mut self) -> R<Expr> {
        let mut e = self.parse_unary()?;
        while self.at_op("*") || self.at_op("/") || self.at_op("%") {
            let tok = self.advance();
            let Tk::Op(op) = tok.tk.clone() else { unreachable!() };
            let r = self.parse_unary()?;
            e = Expr::new(E::Binary(op, Box::new(e), Box::new(r)), tok.line, tok.col);
        }
        Ok(e)
    }

    fn parse_unary(&mut self) -> R<Expr> {
        if self.at_op("-") {
            let tok = self.advance();
            let operand = self.parse_unary()?;
            match operand.k {
                E::Lit(Lit::Int(v)) => return Ok(Expr::new(E::Lit(Lit::Int(-v)), tok.line, tok.col)),
                E::Lit(Lit::Float(v)) => return Ok(Expr::new(E::Lit(Lit::Float(-v)), tok.line, tok.col)),
                _ => return Ok(Expr::new(E::Unary("-".into(), Box::new(operand)), tok.line, tok.col)),
            }
        }
        if self.at_op("!") {
            return Err(self.err_here("`!x` is written `not x` in Jabr", None));
        }
        let p = self.parse_primary()?;
        self.postfix_loop(p, false)
    }

    /// Did a block just end? Then a line that starts with `(`, `[` or `-` is a new one, and
    /// doesn't go on with the `if` or `match` before it.
    fn after_block(&self) -> bool {
        self.prev().is_some_and(|p| matches!(p.tk, Tk::Dedent))
    }

    fn postfix_loop(&mut self, mut e: Expr, tight: bool) -> R<Expr> {
        loop {
            if self.after_block() {
                return Ok(e);
            }
            let tok = self.peek(0).clone();
            if tight && (tok.is_op("(") || tok.is_op("[")) && tok.pos != self.prev().unwrap().end {
                return Ok(e);
            }
            if tok.is_op("(") {
                self.advance();
                let (args, kwargs) = self.parse_args()?;
                e = Expr::new(E::Call(Box::new(e), args, kwargs), tok.line, tok.col);
            } else if tok.is_op(".") {
                self.advance();
                let n = self.peek(0).clone();
                let name = match &n.tk {
                    Tk::Ident(s) => AttrName::Field(s.clone()),
                    Tk::Int(v) => AttrName::Index(*v),
                    _ => {
                        return Err(self.err_here(format!("expected a field name after '.', found {}", describe(&n)), None))
                    }
                };
                self.advance();
                e = Expr::new(E::Attr(Box::new(e), name), n.line, n.col);
            } else if tok.is_op("[") {
                self.advance();
                let idx = self.parse_expr()?;
                self.expect_op("]", None)?;
                e = Expr::new(E::Index(Box::new(e), Box::new(idx)), tok.line, tok.col);
            } else if tok.is_op("?") {
                self.advance();
                e = Expr::new(E::Try(Box::new(e)), tok.line, tok.col);
            } else {
                return Ok(e);
            }
        }
    }

    fn parse_args(&mut self) -> R<(Vec<Expr>, Vec<(String, Expr)>)> {
        let (mut args, mut kwargs) = (vec![], vec![]);
        while !self.at_op(")") {
            if self.at_ident() && self.peek(1).is_op(":") {
                let (n, _) = self.expect_ident(None)?;
                self.advance();
                kwargs.push((n, self.parse_expr()?));
            } else {
                if !kwargs.is_empty() {
                    return Err(self.err_here("positional arguments must come before named ones", None));
                }
                args.push(self.parse_expr()?);
            }
            if !self.accept_op(",") {
                break;
            }
        }
        self.expect_op(")", None)?;
        Ok((args, kwargs))
    }

    fn parse_primary(&mut self) -> R<Expr> {
        let tok = self.peek(0).clone();
        let mk = |k| Expr::new(k, tok.line, tok.col);
        match &tok.tk {
            Tk::Int(v) => {
                self.advance();
                return Ok(mk(E::Lit(Lit::Int(*v))));
            }
            Tk::Float(v) => {
                self.advance();
                return Ok(mk(E::Lit(Lit::Float(*v))));
            }
            Tk::Str(parts) => {
                self.advance();
                return self.make_str(parts, &tok);
            }
            Tk::Ident(s) => {
                self.advance();
                return Ok(mk(E::Name(s.clone())));
            }
            Tk::Kw(k) => match k.as_str() {
                "true" | "false" => {
                    self.advance();
                    return Ok(mk(E::Lit(Lit::Bool(k == "true"))));
                }
                "none" => {
                    self.advance();
                    return Ok(mk(E::Lit(Lit::None)));
                }
                "if" => return self.parse_if(),
                "match" => return self.parse_match(),
                "where" if self.peek(1).is_op("(") => {
                    self.advance();
                    return Ok(mk(E::Name("where".into())));
                }
                _ => {}
            },
            Tk::Op(o) => match o.as_str() {
                "(" => {
                    if self.lambda_paren_ahead() {
                        return self.parse_paren_lambda();
                    }
                    self.advance();
                    if self.accept_op(")") {
                        return Ok(mk(E::Tuple(vec![])));
                    }
                    let first = self.parse_expr()?;
                    if self.accept_op(")") {
                        return Ok(first);
                    }
                    let mut items = vec![first];
                    while self.accept_op(",") {
                        if self.at_op(")") {
                            break;
                        }
                        items.push(self.parse_expr()?);
                    }
                    self.expect_op(")", None)?;
                    return Ok(mk(E::Tuple(items)));
                }
                "[" => {
                    self.advance();
                    let mut items = vec![];
                    while !self.at_op("]") {
                        items.push(self.parse_expr()?);
                        if !self.accept_op(",") {
                            break;
                        }
                    }
                    self.expect_op("]", None)?;
                    return Ok(mk(E::List(items)));
                }
                "{" => {
                    self.advance();
                    let mut pairs = vec![];
                    while !self.at_op("}") {
                        let key = self.parse_expr()?;
                        self.expect_op(":", None)?;
                        pairs.push((key, self.parse_expr()?));
                        if !self.accept_op(",") {
                            break;
                        }
                    }
                    self.expect_op("}", None)?;
                    return Ok(mk(E::Map(pairs)));
                }
                "." => {
                    // field shorthand: .email.lower  ==  it -> it.email.lower
                    self.advance();
                    let n = self.peek(0).clone();
                    let name = match &n.tk {
                        Tk::Ident(s) => AttrName::Field(s.clone()),
                        Tk::Int(v) => AttrName::Index(*v),
                        _ => {
                            return Err(
                                self.err_here(format!("expected a field name after '.', found {}", describe(&n)), None)
                            )
                        }
                    };
                    self.advance();
                    let it = Expr::new(E::Name("__it".into()), tok.line, tok.col);
                    let base = Expr::new(E::Attr(Box::new(it), name), n.line, n.col);
                    let body = self.postfix_loop(base, false)?;
                    return Ok(mk(E::Lambda(vec!["__it".into()], Box::new(body))));
                }
                _ => {}
            },
            _ => {}
        }
        Err(self.err_at(format!("expected an expression, found {}", describe(&tok)), &tok, None))
    }

    fn make_str(&mut self, parts: &[RawPart], tok: &Token) -> R<Expr> {
        if parts.iter().all(|p| matches!(p, RawPart::Text(_))) {
            let s: String = parts.iter().map(|p| if let RawPart::Text(t) = p { t.as_str() } else { "" }).collect();
            return Ok(Expr::new(E::Lit(Lit::Str(s)), tok.line, tok.col));
        }
        let mut out = vec![];
        for p in parts {
            match p {
                RawPart::Text(t) => out.push(StrPart::Text(t.clone())),
                RawPart::Code(src, line, col) => {
                    let toks = Lexer::new(src, *line, *col, true).tokenize()?;
                    let mut sub = Parser::new(toks, src);
                    let e = sub.parse_expr()?;
                    if !sub.at_eof() {
                        return Err(sub.err_here(
                            format!("unexpected {} inside {{}} in a string", describe(sub.peek(0))),
                            None,
                        ));
                    }
                    out.push(StrPart::Code(e));
                }
            }
        }
        Ok(Expr::new(E::Str(out), tok.line, tok.col))
    }

    fn parse_if(&mut self) -> R<Expr> {
        let tok = self.expect_kw("if")?;
        let cond = self.parse_expr()?;
        let then = if self.accept_kw("then") {
            self.parse_expr_or_block()?
        } else if self.at_block_start() {
            self.parse_block()?
        } else {
            return Err(self.err_here(
                format!(
                    "expected `then` or an indented block after the if condition, found {}",
                    describe(self.peek(0))
                ),
                None,
            ));
        };
        let mut else_ = None;
        if self.at_nl() && self.peek(1).is_kw("else") {
            self.advance();
        }
        if self.accept_kw("else") {
            else_ = Some(Box::new(if self.at_kw("if") { self.parse_if()? } else { self.parse_expr_or_block()? }));
        }
        Ok(Expr::new(E::If(Box::new(cond), Box::new(then), else_), tok.line, tok.col))
    }

    fn parse_match(&mut self) -> R<Expr> {
        let tok = self.expect_kw("match")?;
        let subject = self.parse_expr()?;
        if !self.at_block_start() {
            return Err(self.err_here("expected the match arms on the following indented lines", None));
        }
        self.advance();
        self.advance();
        let mut arms = vec![];
        while !self.accept_dedent() {
            if self.at_eof() {
                break;
            }
            let mut pat = self.parse_pattern()?;
            if self.peek(0).is_kw("if") {
                let t = self.advance();
                let cond = self.parse_with()?;
                pat = Pat { k: P::Guard(Box::new(pat), Box::new(cond)), line: t.line, col: t.col };
            }
            self.expect_op("->", Some("'->' after the pattern"))?;
            arms.push((pat, self.parse_expr_or_block()?));
            self.end_line()?;
        }
        Ok(Expr::new(E::Match(Box::new(subject), arms), tok.line, tok.col))
    }
}
