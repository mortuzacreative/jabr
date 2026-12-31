//! Syntax tree. Mirrors jabr/nodes.py; every node carries line and col.

use std::rc::Rc;

#[derive(Clone, Debug)]
pub enum Lit {
    Int(i128),
    Float(f64),
    Str(String),
    Bool(bool),
    None,
}

#[derive(Clone, Debug)]
pub enum StrPart {
    Text(String),
    Code(Expr),
}

#[derive(Clone, Debug)]
pub enum AttrName {
    Field(String),
    Index(i128),
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub k: E,
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, Debug)]
pub enum E {
    Lit(Lit),
    Str(Vec<StrPart>),
    Name(String),
    List(Vec<Expr>),
    Map(Vec<(Expr, Expr)>),
    Tuple(Vec<Expr>),
    Lambda(Vec<String>, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>, Vec<(String, Expr)>),
    Attr(Box<Expr>, AttrName),
    Index(Box<Expr>, Box<Expr>),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Pipe(Box<Expr>, Box<Expr>, Vec<Expr>),
    With(Box<Expr>, Vec<(String, Expr)>),
    If(Box<Expr>, Box<Expr>, Option<Box<Expr>>),
    Match(Box<Expr>, Vec<(Pat, Expr)>),
    Try(Box<Expr>),
    Block(Vec<Expr>),
    // statements
    Let(Pat, bool, Option<TypeExpr>, Box<Expr>),
    Assign(Box<Expr>, String, Box<Expr>),
    For(Pat, Box<Expr>, Box<Expr>),
    While(Box<Expr>, Box<Expr>),
    Return(Option<Box<Expr>>),
    Break,
    Continue,
}

impl Expr {
    pub fn new(k: E, line: usize, col: usize) -> Self {
        Expr { k, line, col }
    }
    pub fn is_statement(&self) -> bool {
        matches!(self.k, E::Let(..) | E::Assign(..) | E::For(..) | E::While(..))
    }

    /// Direct children in the same order as the Python dataclass fields (used for walks).
    pub fn children(&self) -> Vec<&Expr> {
        match &self.k {
            E::Lit(_) | E::Name(_) | E::Break | E::Continue => vec![],
            E::Str(parts) => parts.iter().filter_map(|p| if let StrPart::Code(e) = p { Some(e) } else { None }).collect(),
            E::List(items) | E::Tuple(items) | E::Block(items) => items.iter().collect(),
            E::Map(pairs) => pairs.iter().flat_map(|(k, v)| [k, v]).collect(),
            E::Lambda(_, body) => vec![body],
            E::Call(f, args, kwargs) => {
                let mut v: Vec<&Expr> = vec![f];
                v.extend(args.iter());
                v.extend(kwargs.iter().map(|(_, e)| e));
                v
            }
            E::Attr(o, _) => vec![o],
            E::Index(o, i) => vec![o, i],
            E::Unary(_, o) => vec![o],
            E::Binary(_, l, r) => vec![l, r],
            E::Pipe(l, f, args) => {
                let mut v: Vec<&Expr> = vec![l, f];
                v.extend(args.iter());
                v
            }
            E::With(o, ups) => {
                let mut v: Vec<&Expr> = vec![o];
                v.extend(ups.iter().map(|(_, e)| e));
                v
            }
            E::If(c, t, e) => {
                let mut v: Vec<&Expr> = vec![c, t];
                if let Some(e) = e {
                    v.push(e);
                }
                v
            }
            E::Match(s, arms) => {
                let mut v: Vec<&Expr> = vec![s];
                for (p, b) in arms {
                    if let P::Guard(_, g) = &p.k {
                        v.push(g);
                    }
                    v.push(b);
                }
                v
            }
            E::Try(e) => vec![e],
            E::Let(_, _, _, v) => vec![v],
            E::Assign(t, _, v) => vec![t, v],
            E::For(_, it, body) => vec![it, body],
            E::While(c, b) => vec![c, b],
            E::Return(v) => v.iter().map(|b| b.as_ref()).collect(),
        }
    }

    /// The same children as `children`, to change in place.
    pub fn children_mut(&mut self) -> Vec<&mut Expr> {
        match &mut self.k {
            E::Lit(_) | E::Name(_) | E::Break | E::Continue => vec![],
            E::Str(parts) => parts.iter_mut().filter_map(|p| if let StrPart::Code(e) = p { Some(e) } else { None }).collect(),
            E::List(items) | E::Tuple(items) | E::Block(items) => items.iter_mut().collect(),
            E::Map(pairs) => pairs.iter_mut().flat_map(|(k, v)| [k, v]).collect(),
            E::Lambda(_, body) => vec![body],
            E::Call(f, args, kwargs) => {
                let mut v: Vec<&mut Expr> = vec![f];
                v.extend(args.iter_mut());
                v.extend(kwargs.iter_mut().map(|(_, e)| e));
                v
            }
            E::Attr(o, _) => vec![o],
            E::Index(o, i) => vec![o, i],
            E::Unary(_, o) => vec![o],
            E::Binary(_, l, r) => vec![l, r],
            E::Pipe(l, f, args) => {
                let mut v: Vec<&mut Expr> = vec![l, f];
                v.extend(args.iter_mut());
                v
            }
            E::With(o, ups) => {
                let mut v: Vec<&mut Expr> = vec![o];
                v.extend(ups.iter_mut().map(|(_, e)| e));
                v
            }
            E::If(c, t, e) => {
                let mut v: Vec<&mut Expr> = vec![c, t];
                if let Some(e) = e {
                    v.push(e);
                }
                v
            }
            E::Match(s, arms) => {
                let mut v: Vec<&mut Expr> = vec![s];
                for (p, b) in arms.iter_mut() {
                    if let P::Guard(_, g) = &mut p.k {
                        v.push(g);
                    }
                    v.push(b);
                }
                v
            }
            E::Try(e) => vec![e],
            E::Let(_, _, _, v) => vec![v],
            E::Assign(t, _, v) => vec![t, v],
            E::For(_, it, body) => vec![it, body],
            E::While(c, b) => vec![c, b],
            E::Return(v) => v.iter_mut().map(|b| b.as_mut()).collect(),
        }
    }

    pub fn walk<'a>(&'a self, f: &mut dyn FnMut(&'a Expr)) {
        f(self);
        for c in self.children() {
            c.walk(f);
        }
    }
}

#[derive(Clone, Debug)]
pub struct Pat {
    pub k: P,
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, Debug)]
pub enum P {
    Wild,
    Bind(String),
    Lit(Lit),
    Ctor(String, Vec<Pat>),
    Tuple(Vec<Pat>),
    /// `[a, b]` (exactly these items) or `[a, ..rest]` (one or more): the rest binding is
    /// Some("_") for a bare `..`, None without `..`.
    List(Vec<Pat>, Option<String>),
    /// `pattern if cond`: only at the top of a match arm.
    Guard(Box<Pat>, Box<Expr>),
}

impl Pat {
    /// The names this pattern binds (`..rest` included).
    pub fn names(&self) -> Vec<String> {
        match &self.k {
            P::Bind(n) => vec![n.clone()],
            P::Ctor(_, ps) | P::Tuple(ps) => ps.iter().flat_map(|p| p.names()).collect(),
            P::List(ps, rest) => {
                let mut v: Vec<String> = ps.iter().flat_map(|p| p.names()).collect();
                v.extend(rest.iter().filter(|r| *r != "_").cloned());
                v
            }
            P::Guard(p, _) => p.names(),
            _ => vec![],
        }
    }
}

#[derive(Clone, Debug)]
pub struct TypeExpr {
    pub k: T,
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, Debug)]
pub enum T {
    Name(String),
    List(Box<TypeExpr>),
    Map(Box<TypeExpr>, Box<TypeExpr>),
    Opt(Box<TypeExpr>),
    Res(Box<TypeExpr>, Box<TypeExpr>),
    Tuple(Vec<TypeExpr>),
    Fn(Vec<TypeExpr>, Box<TypeExpr>),
}

#[derive(Clone, Debug)]
pub struct Param {
    pub name: String,
    pub ty: TypeExpr,
    pub line: usize,
    pub col: usize,
    /// The value when a call leaves this argument out, and its source text.
    pub default: Option<(Expr, String)>,
}

#[derive(Clone, Debug)]
pub struct FnDef {
    pub name: String,
    pub params: Vec<Param>,
    pub ret: Option<TypeExpr>,
    pub effects: Vec<String>,
    pub requires: Vec<(Expr, String)>,
    pub ensures: Vec<(Expr, String)>,
    pub body: Expr,
    pub is_pub: bool,
    pub line: usize,
    pub col: usize,
    /// In a copy of a generic function (see lower::copy_of): "<int, str>", what its letters stand
    /// for. With the name, it tells the copies from each other. Ends in "#..." in a part of a
    /// function compiled on its own (see lower::add_parts).
    pub inst: String,
}

/// Is this type name a type letter (`a` in `fn same(x: a) -> a`)?
pub fn type_letter(name: &str) -> Option<char> {
    let mut cs = name.chars();
    cs.next().filter(|c| c.is_ascii_lowercase() && cs.next().is_none())
}

impl TypeExpr {
    /// Call `f` for each name in this type, in order.
    pub fn names(&self, f: &mut dyn FnMut(&str)) {
        match &self.k {
            T::Name(n) => f(n),
            T::List(x) | T::Opt(x) => x.names(f),
            T::Map(a, b) | T::Res(a, b) => {
                a.names(f);
                b.names(f);
            }
            T::Tuple(ts) => ts.iter().for_each(|x| x.names(f)),
            T::Fn(ps, r) => {
                ps.iter().for_each(|x| x.names(f));
                r.names(f);
            }
        }
    }
}

impl FnDef {
    /// How many arguments a call must give: those before the first parameter with a default.
    pub fn required(&self) -> usize {
        self.params.iter().filter(|p| p.default.is_none()).count()
    }

    /// Is `x.f` the call f(x)? (Else it needs more arguments: `x.f(y)`.)
    pub fn called_by_dot(&self) -> bool {
        !self.params.is_empty() && self.required() <= 1
    }

    /// The type letters of a generic function: those in its parameters, in order.
    pub fn letters(&self) -> Vec<char> {
        let mut out = vec![];
        for p in &self.params {
            p.ty.names(&mut |n| {
                if let Some(c) = type_letter(n).filter(|c| !out.contains(c)) {
                    out.push(c);
                }
            });
        }
        out
    }
}

#[derive(Clone, Debug)]
pub enum TypeDefKind {
    Record(Vec<(String, TypeExpr)>),
    Sum(Vec<(String, Vec<(String, TypeExpr)>)>),
    Alias(TypeExpr, Option<(Expr, String)>),
}

#[derive(Debug)]
pub struct TypeDef {
    pub name: String,
    pub kind: TypeDefKind,
    pub is_pub: bool,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug)]
pub struct TestDef {
    pub name: String,
    pub body: Expr,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug)]
pub struct Use {
    pub path: Vec<String>,
    pub names: Option<Vec<String>>,
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, Debug)]
pub enum Item {
    Fn(Rc<FnDef>),
    Type(Rc<TypeDef>),
    Test(Rc<TestDef>),
    Use(Rc<Use>),
    Stmt(Rc<Expr>),
}
