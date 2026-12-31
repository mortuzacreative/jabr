//! Source text to tokens, including INDENT / DEDENT for blocks. Mirrors jabr/lexer.py.

use crate::error::JabrError;

const KEYWORDS: [&str; 28] = [
    "fn", "let", "var", "if", "then", "else", "match", "for", "in", "while", "return", "type", "use", "pub",
    "requires", "ensures", "where", "test", "uses", "with", "break", "continue", "true", "false", "none", "and", "or", "not",
];
const TWO_CHAR_OPS: [&str; 9] = ["->", "==", "!=", "<=", ">=", "+=", "-=", "*=", "/="];
const ONE_CHAR_OPS: &str = "+-*/%<>=|.,:()[]{}?!";

#[derive(Clone, Debug, PartialEq)]
pub enum RawPart {
    Text(String),
    Code(String, usize, usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tk {
    Int(i128),
    Float(f64),
    Str(Vec<RawPart>),
    Ident(String),
    Kw(String),
    Op(String),
    Newline,
    Indent,
    Dedent,
    Eof,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tk: Tk,
    pub line: usize,
    pub col: usize,
    pub pos: usize,
    pub end: usize,
}

impl Token {
    pub fn is_op(&self, v: &str) -> bool {
        matches!(&self.tk, Tk::Op(o) if o == v)
    }
    pub fn is_kw(&self, v: &str) -> bool {
        matches!(&self.tk, Tk::Kw(o) if o == v)
    }
}

/// Python's repr() of a float, close enough for messages: 1.0, 2.5, 1e+20.
pub fn py_float(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if f == f.trunc() && f.abs() < 1e16 {
        format!("{:.1}", f)
    } else {
        format!("{}", f)
    }
}

pub fn describe(t: &Token) -> String {
    match &t.tk {
        Tk::Newline => "end of line".into(),
        Tk::Indent => "an indented block".into(),
        Tk::Dedent => "end of block".into(),
        Tk::Eof => "end of file".into(),
        Tk::Str(_) => "a string".into(),
        Tk::Int(v) => format!("number {}", v),
        Tk::Float(v) => format!("number {}", py_float(*v)),
        Tk::Kw(k) => format!("keyword '{}'", k),
        Tk::Ident(s) | Tk::Op(s) => format!("'{}'", s),
    }
}

pub struct Lexer {
    src: Vec<char>,
    i: usize,
    line: usize,
    col: usize,
    toks: Vec<Token>,
    indents: Vec<usize>,
    expr_mode: bool,
    base_depth: usize,
    depth: usize,
}

type R<T> = Result<T, JabrError>;

impl Lexer {
    pub fn new(src: &str, line: usize, col: usize, expr_mode: bool) -> Self {
        let s = src.replace("\r\n", "\n").replace('\r', "\n");
        let base = if expr_mode { 1 } else { 0 };
        Lexer {
            src: s.chars().collect(),
            i: 0,
            line,
            col,
            toks: vec![],
            indents: vec![0],
            expr_mode,
            base_depth: base,
            depth: base,
        }
    }

    fn err(&self, msg: impl Into<String>, code: &str) -> JabrError {
        JabrError::new(msg, self.line, self.col, code)
    }

    fn peek(&self, k: usize) -> char {
        self.src.get(self.i + k).copied().unwrap_or('\0')
    }

    fn adv(&mut self, n: usize) {
        for _ in 0..n {
            if self.i >= self.src.len() {
                return;
            }
            if self.src[self.i] == '\n' {
                self.line += 1;
                self.col = 1;
            } else {
                self.col += 1;
            }
            self.i += 1;
        }
    }

    fn add(&mut self, tk: Tk, line: usize, col: usize, start: usize) {
        self.toks.push(Token { tk, line, col, pos: start, end: self.i });
    }

    fn push_newline(&mut self) {
        let last = self.toks.last().unwrap().clone();
        self.toks.push(Token { tk: Tk::Newline, line: last.line, col: last.col, pos: last.end, end: last.end });
    }

    pub fn tokenize(mut self) -> R<Vec<Token>> {
        let mut line_start = !self.expr_mode;
        let mut pending_nl = false;
        loop {
            if line_start && self.depth == 0 {
                line_start = false;
                let mut width = 0;
                while self.peek(0) == ' ' || self.peek(0) == '\t' {
                    if self.peek(0) == '\t' {
                        return Err(self.err("tabs are not allowed for indentation; use 2 spaces", "E0102"));
                    }
                    width += 1;
                    self.adv(1);
                }
                let c = self.peek(0);
                if c == '\0' {
                    break;
                }
                if c == '\n' || c == '#' {
                    while self.peek(0) != '\n' && self.peek(0) != '\0' {
                        self.adv(1);
                    }
                    self.adv(1);
                    line_start = true;
                    continue;
                }
                if c == '|' && pending_nl {
                    pending_nl = false; // a line starting with | continues the previous line
                } else {
                    if pending_nl {
                        self.push_newline();
                        pending_nl = false;
                    }
                    let top = *self.indents.last().unwrap();
                    if width > top {
                        if self.toks.is_empty() {
                            return Err(self.err("unexpected indentation at the start of the file", "E0103"));
                        }
                        self.indents.push(width);
                        self.add(Tk::Indent, self.line, self.col, self.i);
                    } else if width < top {
                        while width < *self.indents.last().unwrap() {
                            self.indents.pop();
                            self.add(Tk::Dedent, self.line, self.col, self.i);
                        }
                        if width != *self.indents.last().unwrap() {
                            return Err(self.err("this line's indentation doesn't match any outer block", "E0104"));
                        }
                    }
                }
            }

            let c = self.peek(0);
            if c == '\0' {
                break;
            }
            if c == '\n' {
                self.adv(1);
                if self.depth == 0 {
                    pending_nl = true;
                    line_start = true;
                }
                continue;
            }
            if c == ' ' || c == '\t' {
                self.adv(1);
                continue;
            }
            if c == '#' {
                while self.peek(0) != '\n' && self.peek(0) != '\0' {
                    self.adv(1);
                }
                continue;
            }
            let (line, col, start) = (self.line, self.col, self.i);
            if c.is_ascii_digit() {
                self.number()?;
                continue;
            }
            if c == 'r' && self.peek(1) == '"' {
                self.adv(1);
                self.string(true, line, col, start)?;
                continue;
            }
            if c.is_alphabetic() || c == '_' {
                while self.peek(0).is_alphanumeric() || self.peek(0) == '_' {
                    self.adv(1);
                }
                let word: String = self.src[start..self.i].iter().collect();
                let tk = if KEYWORDS.contains(&word.as_str()) { Tk::Kw(word) } else { Tk::Ident(word) };
                self.add(tk, line, col, start);
                continue;
            }
            if c == '"' {
                self.string(false, line, col, start)?;
                continue;
            }
            let two: String = self.src[self.i..(self.i + 2).min(self.src.len())].iter().collect();
            if TWO_CHAR_OPS.contains(&two.as_str()) {
                self.adv(2);
                self.add(Tk::Op(two), line, col, start);
                continue;
            }
            if ONE_CHAR_OPS.contains(c) {
                if "([{".contains(c) {
                    self.depth += 1;
                } else if ")]}".contains(c) {
                    if self.depth == self.base_depth {
                        return Err(self.err(format!("unmatched '{}'", c), "E0105"));
                    }
                    self.depth -= 1;
                }
                self.adv(1);
                self.add(Tk::Op(c.to_string()), line, col, start);
                continue;
            }
            if c == '&' {
                return Err(self.err("unexpected '&': Jabr writes `and` instead of `&&`", "E0106"));
            }
            return Err(self.err(format!("unexpected character '{}'", c), "E0106"));
        }

        if self.depth != self.base_depth {
            return Err(self.err("a bracket was opened but never closed", "E0105"));
        }
        if !self.expr_mode {
            if let Some(last) = self.toks.last() {
                if last.tk != Tk::Newline {
                    self.push_newline();
                }
            }
            while self.indents.len() > 1 {
                self.indents.pop();
                self.add(Tk::Dedent, self.line, self.col, self.i);
            }
        }
        self.add(Tk::Eof, self.line, self.col, self.i);
        Ok(self.toks)
    }

    fn number(&mut self) -> R<()> {
        let (line, col, start) = (self.line, self.col, self.i);
        let after_dot = self.toks.last().map_or(false, |t| t.is_op(".") && t.end == start);
        if self.peek(0) == '0' && (self.peek(1) == 'x' || self.peek(1) == 'X') {
            self.adv(2);
            let s = self.i;
            while self.peek(0).is_alphanumeric() || self.peek(0) == '_' {
                self.adv(1);
            }
            let text: String = self.src[s..self.i].iter().filter(|c| **c != '_').collect();
            let v = i128::from_str_radix(&text, 16)
                .map_err(|_| JabrError::new("invalid hex number", line, col, "E0110"))?;
            self.add(Tk::Int(v), line, col, start);
            return Ok(());
        }
        while self.peek(0).is_ascii_digit() || self.peek(0) == '_' {
            self.adv(1);
        }
        let mut is_float = false;
        if !after_dot && self.peek(0) == '.' && self.peek(1).is_ascii_digit() {
            is_float = true;
            self.adv(1);
            while self.peek(0).is_ascii_digit() || self.peek(0) == '_' {
                self.adv(1);
            }
        }
        if !after_dot
            && (self.peek(0) == 'e' || self.peek(0) == 'E')
            && (self.peek(1).is_ascii_digit()
                || ((self.peek(1) == '+' || self.peek(1) == '-') && self.peek(2).is_ascii_digit()))
        {
            is_float = true;
            self.adv(1);
            if self.peek(0) == '+' || self.peek(0) == '-' {
                self.adv(1);
            }
            while self.peek(0).is_ascii_digit() {
                self.adv(1);
            }
        }
        if self.peek(0).is_alphabetic() || self.peek(0) == '_' {
            return Err(JabrError::new("invalid number literal", line, col, "E0110"));
        }
        let text: String = self.src[start..self.i].iter().filter(|c| **c != '_').collect();
        let bad = || JabrError::new("invalid number literal", line, col, "E0110");
        if is_float {
            let v: f64 = text.parse().map_err(|_| bad())?;
            self.add(Tk::Float(v), line, col, start);
        } else {
            let v: i128 = text.parse().map_err(|_| bad())?;
            self.add(Tk::Int(v), line, col, start);
        }
        Ok(())
    }

    fn starts_with(&self, s: &str) -> bool {
        let chars: Vec<char> = s.chars().collect();
        self.src.len() >= self.i + chars.len() && self.src[self.i..self.i + chars.len()] == chars[..]
    }

    fn string(&mut self, raw: bool, line: usize, col: usize, start: usize) -> R<()> {
        let triple = self.starts_with("\"\"\"");
        let q = if triple { "\"\"\"" } else { "\"" };
        self.adv(q.len());
        let mut parts: Vec<RawPart> = vec![];
        let mut buf = String::new();
        loop {
            if self.i >= self.src.len() {
                return Err(JabrError::new("unterminated string", line, col, "E0107"));
            }
            if self.starts_with(q) {
                self.adv(q.len());
                break;
            }
            let c = self.peek(0);
            if c == '\n' && !triple {
                return Err(JabrError::new(
                    "unterminated string (use \"\"\" for multi-line strings)",
                    line,
                    col,
                    "E0107",
                ));
            }
            if c == '\\' && !raw {
                let n = self.peek(1);
                let esc = match n {
                    'n' => '\n',
                    't' => '\t',
                    '"' => '"',
                    '\\' => '\\',
                    '{' => '{',
                    '}' => '}',
                    'r' => '\r',
                    '0' => '\0',
                    _ => return Err(self.err(format!("unknown escape '\\{}'", n), "E0108")),
                };
                buf.push(esc);
                self.adv(2);
                continue;
            }
            if c == '{' && !raw {
                if !buf.is_empty() {
                    parts.push(RawPart::Text(std::mem::take(&mut buf)));
                }
                self.adv(1);
                let (eline, ecol, s) = (self.line, self.col, self.i);
                let mut depth = 1;
                loop {
                    if self.i >= self.src.len() {
                        return Err(JabrError::new("unterminated '{' inside string", eline, ecol, "E0109"));
                    }
                    let ch = self.peek(0);
                    if ch == '"' {
                        self.adv(1);
                        while self.i < self.src.len() && self.peek(0) != '"' {
                            if self.peek(0) == '\\' {
                                self.adv(1);
                            }
                            self.adv(1);
                        }
                        self.adv(1);
                        continue;
                    }
                    if ch == '{' {
                        depth += 1;
                    } else if ch == '}' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    self.adv(1);
                }
                let code: String = self.src[s..self.i].iter().collect();
                self.adv(1);
                if code.trim().is_empty() {
                    return Err(JabrError::new(
                        "empty {} in string; write \\{ for a literal brace",
                        eline,
                        ecol,
                        "E0109",
                    ));
                }
                parts.push(RawPart::Code(code, eline, ecol));
                continue;
            }
            buf.push(c);
            self.adv(1);
        }
        if !buf.is_empty() || parts.is_empty() {
            parts.push(RawPart::Text(buf));
        }
        self.add(Tk::Str(parts), line, col, start);
        Ok(())
    }
}
