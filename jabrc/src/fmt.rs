//! `jabr fmt`: one canonical layout for Jabr source.
//!
//! The formatter works on tokens, so it keeps the program's own line structure, every literal
//! exactly as written, and every comment. What it decides:
//!
//! - indentation: 2 spaces per block; a line inside brackets gets 2 more per open bracket, and
//!   a line that starts with `|` (continuing a pipeline) gets 2 more;
//! - spaces: one around operators, `->`, `|`, `=` and after `,` and `:`; none inside brackets,
//!   before `,` `:` `?`, around `.`, or after a unary minus;
//! - a space between a name and `(` or `[` is kept as written (none or one), because it
//!   matters: `map (x -> x)` passes a lambda to a pipeline step, `f(x)` calls f;
//! - blank lines: at most one in a row, none at the start or end; comments stay where they are
//!   (two spaces before a comment after code); the file ends with one newline.
//!
//! The result is parsed again and compared with the original: if the meaning would change,
//! nothing is written (that would be a bug in the formatter).

use crate::ast::{Item, TypeDefKind};
use crate::error::JabrError;
use crate::lexer::{Lexer, Tk, Token};
use crate::parser::parse_source;

fn is_word(t: &Tk) -> bool {
    matches!(t, Tk::Ident(_) | Tk::Kw(_) | Tk::Int(_) | Tk::Float(_) | Tk::Str(_))
}

fn op(t: &Token) -> &str {
    match &t.tk {
        Tk::Op(o) => o.as_str(),
        _ => "",
    }
}

/// Does `t` end a value (so a `-` after it subtracts rather than negates)?
fn ends_value(t: &Token) -> bool {
    match &t.tk {
        Tk::Ident(_) | Tk::Int(_) | Tk::Float(_) | Tk::Str(_) => true,
        Tk::Kw(k) => matches!(k.as_str(), "true" | "false" | "none"),
        Tk::Op(o) => matches!(o.as_str(), ")" | "]" | "}" | "?"),
        _ => false,
    }
}

pub fn format(src: &str) -> Result<String, JabrError> {
    let src = src.replace("\r\n", "\n").replace('\r', "\n");
    let before = parse_source(&src)?;
    let toks = Lexer::new(&src, 1, 1, false).tokenize()?;
    let chars: Vec<char> = src.chars().collect();
    let text = |t: &Token| -> String { chars[t.pos..t.end].iter().collect() };

    // source line of every char offset, and the comment on each line (with "is it alone")
    let mut line_of = Vec::with_capacity(chars.len() + 1);
    let mut line = 1;
    for c in &chars {
        line_of.push(line);
        if *c == '\n' {
            line += 1;
        }
    }
    line_of.push(line);
    let n_lines = line;
    let mut comments: Vec<Option<(String, bool)>> = vec![None; n_lines + 2];
    let real: Vec<&Token> = toks.iter().filter(|t| !matches!(t.tk, Tk::Newline | Tk::Indent | Tk::Dedent | Tk::Eof)).collect();
    let mut gaps: Vec<(usize, usize)> = vec![];
    let mut at = 0;
    for t in &real {
        gaps.push((at, t.pos));
        at = t.end;
    }
    gaps.push((at, chars.len()));
    for (a, b) in gaps {
        let mut i = a;
        while i < b {
            if chars[i] == '#' {
                let start = i;
                while i < b && chars[i] != '\n' {
                    i += 1;
                }
                let body: String = chars[start..i].iter().collect::<String>().trim_end().to_string();
                let ln = line_of[start];
                let mut j = start;
                while j > 0 && chars[j - 1] != '\n' && (chars[j - 1] == ' ' || chars[j - 1] == '\t') {
                    j -= 1;
                }
                let alone = j == 0 || chars[j - 1] == '\n';
                comments[ln] = Some((body, alone));
            }
            i += 1;
        }
    }
    let mut has_token = vec![false; n_lines + 2];
    for t in &real {
        has_token[t.line] = true;
    }
    let blank = |ln: usize| -> bool { !has_token[ln] && comments[ln].is_none() };

    let mut out = String::new();
    let mut level = 0usize;
    let mut depth = 0usize; // open brackets
    let mut prev: Option<&Token> = None; // previous real token on the current logical line
    let mut last_line = 0usize; // source line of the last token written
    let mut logical_start = true;
    let mut wrote_any = false;

    // Top-level items (a fn, type, test, statement...): which ones span several lines. Those
    // get a blank line before and after them.
    let mut multi: Vec<bool> = vec![];
    {
        let (mut lvl, mut start, mut first_line) = (0usize, true, 0usize);
        for t in &toks {
            match &t.tk {
                Tk::Indent => lvl += 1,
                Tk::Dedent => lvl = lvl.saturating_sub(1),
                Tk::Newline => start = true,
                Tk::Eof => {}
                _ => {
                    if start && lvl == 0 {
                        multi.push(false);
                        first_line = t.line;
                    }
                    if t.line != first_line {
                        *multi.last_mut().unwrap() = true;
                    }
                    start = false;
                }
            }
        }
    }
    let mut item = 0usize; // top-level items started so far

    // write what lies on source lines (from, to): alone comments and (collapsed) blank lines;
    // `force_blank`: start with a blank line even if the source had none
    let gap_lines = |out: &mut String, from: usize, to: usize, indent: usize, wrote_any: &mut bool, force_blank: bool| {
        let mut pending_blank = force_blank && *wrote_any;
        for ln in from..to {
            if blank(ln) {
                pending_blank = *wrote_any;
                continue;
            }
            if let Some((c, true)) = &comments[ln] {
                if pending_blank {
                    out.push('\n');
                    pending_blank = false;
                }
                out.push_str(&" ".repeat(indent));
                out.push_str(c);
                out.push('\n');
                *wrote_any = true;
            }
        }
        if pending_blank {
            out.push('\n');
        }
    };

    for t in &toks {
        match &t.tk {
            Tk::Indent => {
                level += 1;
                continue;
            }
            Tk::Dedent => {
                level = level.saturating_sub(1);
                continue;
            }
            Tk::Newline => {
                logical_start = true;
                prev = None;
                continue;
            }
            Tk::Eof => continue,
            _ => {}
        }
        let opener = matches!(op(t), "(" | "[" | "{");
        let closer = matches!(op(t), ")" | "]" | "}");
        if t.line != last_line {
            // a new physical line: finish the previous one
            if wrote_any {
                if let Some((c, false)) = &comments[last_line] {
                    out.push_str("  ");
                    out.push_str(c);
                }
                out.push('\n');
            }
            let indent = if logical_start {
                level * 2
            } else if depth > 0 {
                level * 2 + 2 * (if closer { depth - 1 } else { depth })
            } else {
                level * 2 + 2 // a line starting with `|` continues the one before
            };
            let mut force_blank = false;
            if logical_start && level == 0 {
                force_blank = item > 0 && (multi[item] || multi[item - 1]);
                item += 1;
            }
            gap_lines(&mut out, last_line + 1, t.line, if logical_start { level * 2 } else { indent }, &mut wrote_any, force_blank);
            out.push_str(&" ".repeat(indent));
            last_line = t.line;
            wrote_any = true;
        } else if let Some(p) = prev {
            // spacing between two tokens on one line
            let ws = t.pos > p.end && chars[p.end..t.pos].iter().any(|c| c.is_whitespace());
            let (po, no) = (op(p), op(t));
            let unary_minus = po == "-" && !p_before_is_value(&toks, p);
            let space = if matches!(po, "(" | "[" | "{") || matches!(no, ")" | "]" | "}" | "," | ":" | "?") {
                false
            } else if no == "." {
                ws && !matches!(po, "(" | "[" | "{")
            } else if po == "." || unary_minus {
                false
            } else if opener && (ends_value(p) || matches!(&p.tk, Tk::Kw(k) if k == "where")) {
                // (`where` is also the name of a pipeline step: `xs | where (x -> x > 0)`)
                ws // `f(x)` calls; `map (x -> x)` passes an argument: keep which one it was
            } else {
                true
            };
            if space {
                out.push(' ');
            }
        }
        out.push_str(&text(t));
        if opener {
            depth += 1;
        } else if closer {
            depth = depth.saturating_sub(1);
        }
        prev = Some(t);
        logical_start = false;
    }
    if wrote_any {
        if let Some((c, false)) = &comments[last_line] {
            out.push_str("  ");
            out.push_str(c);
        }
        out.push('\n');
    }
    // comments after the last line of code
    let mut tail = String::new();
    gap_lines(&mut tail, last_line + 1, n_lines + 1, 0, &mut wrote_any, false);
    out.push_str(&tail);
    while out.ends_with("\n\n") {
        out.pop();
    }
    if out.trim().is_empty() {
        out.clear();
    }

    let after = parse_source(&out).map_err(|e| {
        JabrError::new(format!("internal formatter error: the result doesn't parse ({})", e.msg), e.line, e.col, "E0803")
    })?;
    if shape(&before) != shape(&after) {
        if std::env::var("JABR_FMT_DEBUG").is_ok() {
            eprintln!("{}", out); // debugging: the rejected result
        }
        return Err(JabrError::new(
            "internal formatter error: the formatted code would mean something different, so the file was left as it is",
            0,
            0,
            "E0803",
        ));
    }
    Ok(out)
}

/// Is the token before `minus` (on the same logical line) the end of a value?
fn p_before_is_value(toks: &[Token], minus: &Token) -> bool {
    let i = toks.iter().position(|t| std::ptr::eq(t, minus)).unwrap_or(0);
    match i.checked_sub(1).map(|j| &toks[j]) {
        Some(t) if !matches!(t.tk, Tk::Newline | Tk::Indent | Tk::Dedent) => ends_value(t),
        _ => false,
    }
}

/// What a file means: its syntax tree without positions, and without the source text of
/// contracts and refinements (kept for error messages, and re-spaced by formatting).
fn shape(items: &[Item]) -> String {
    let mut parts = vec![];
    for item in items {
        let text = match item {
            Item::Fn(d) => {
                let mut d = (**d).clone();
                for (_, t) in d.requires.iter_mut().chain(d.ensures.iter_mut()) {
                    t.clear();
                }
                for (_, t) in d.params.iter_mut().filter_map(|p| p.default.as_mut()) {
                    t.clear();
                }
                format!("{:?}", d)
            }
            Item::Type(t) => match &t.kind {
                TypeDefKind::Alias(base, Some((e, _))) => format!("alias {} {:?} {:?}", t.name, base, e),
                _ => format!("{:?}", t),
            },
            other => format!("{:?}", other),
        };
        parts.push(strip_positions(&text));
    }
    parts.join("\n")
}

/// The syntax tree's text without line and column numbers, to compare two versions of a file.
fn strip_positions(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < b.len() {
        let rest: String = b[i..(i + 6).min(b.len())].iter().collect();
        if rest.starts_with("line: ") || rest.starts_with("col: ") {
            let skip = if rest.starts_with("line: ") { 6 } else { 5 };
            out.extend(&b[i..i + skip]);
            i += skip;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            out.push('0');
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::format;

    #[test]
    fn canonical_layout() {
        let src = "fn  add(a:int,b :int)->int=a+b\n\n\n# keep me\nlet xs=[1,2 ,3]|map (x->x*-2)  # trailing\nif xs[0]>0\n    print( xs )\n";
        let want = "fn add(a: int, b: int) -> int = a + b\n\n# keep me\nlet xs = [1, 2, 3] | map (x -> x * -2)  # trailing\n\nif xs[0] > 0\n  print(xs)\n";
        assert_eq!(format(src).unwrap(), want);
        assert_eq!(format(want).unwrap(), want);
    }
}
