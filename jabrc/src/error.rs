//! Error type shared by every stage. Same codes, messages and JSON shape as the Python version.

#[derive(Clone, Debug)]
pub struct JabrError {
    pub msg: String,
    pub line: usize,
    pub col: usize,
    pub code: String,
    pub fix: Option<String>,
    pub file: Option<String>,
    /// more lines to show, as the interpreter's `extra`: ("values", [(name, value)]) or a text
    pub extra: Vec<(String, Extra)>,
    /// the calls an error happened in, innermost first ("fn name"), as the interpreter's trace
    pub trace: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum Extra {
    Text(String),
    Values(Vec<(String, String)>),
}

impl JabrError {
    pub fn new(msg: impl Into<String>, line: usize, col: usize, code: &str) -> Self {
        JabrError { msg: msg.into(), line, col, code: code.to_string(), fix: None, file: None, extra: vec![], trace: vec![] }
    }

    pub fn with_fix(mut self, fix: Option<String>) -> Self {
        self.fix = fix;
        self
    }

    pub fn format(&self, src: Option<&str>) -> String {
        let file = self.file.clone().unwrap_or_else(|| "<input>".to_string());
        let mut out = vec![format!("{}:{}:{}: error[{}]: {}", file, self.line, self.col, self.code, self.msg)];
        if let Some(src) = src {
            let lines: Vec<&str> = src.split('\n').collect();
            if self.line > 0 && self.line <= lines.len() {
                let num = self.line.to_string();
                out.push(format!("  {} | {}", num, lines[self.line - 1].trim_end_matches('\r')));
                out.push(format!("  {} | {}^", " ".repeat(num.len()), " ".repeat(self.col.max(1) - 1)));
            }
        }
        for (key, value) in &self.extra {
            let v = match value {
                Extra::Text(t) => t.clone(),
                Extra::Values(vs) => vs.iter().map(|(k, v)| format!("{} = {}", k, v)).collect::<Vec<_>>().join(", "),
            };
            out.push(format!("  {}: {}", key, v));
        }
        if let Some(fix) = &self.fix {
            out.push(format!("  fix: {}", fix));
        }
        for t in &self.trace {
            out.push(format!("  in {}", t));
        }
        out.join("\n")
    }

    pub fn to_json(&self) -> String {
        let mut parts = vec![
            format!("\"file\": {}", self.file.as_deref().map(json_str).unwrap_or_else(|| "null".into())),
            format!("\"line\": {}", self.line),
            format!("\"col\": {}", self.col),
            format!("\"code\": {}", json_str(&self.code)),
            format!("\"msg\": {}", json_str(&self.msg)),
        ];
        if let Some(fix) = &self.fix {
            parts.push(format!("\"fix\": {}", json_str(fix)));
        }
        for (key, value) in &self.extra {
            let v = match value {
                Extra::Text(t) => json_str(t),
                Extra::Values(vs) => format!("{{{}}}", vs.iter().map(|(k, v)| format!("{}: {}", json_str(k), json_str(v))).collect::<Vec<_>>().join(", ")),
            };
            parts.push(format!("{}: {}", json_str(key), v));
        }
        if !self.trace.is_empty() {
            parts.push(format!("\"trace\": [{}]", self.trace.iter().map(|t| json_str(t)).collect::<Vec<_>>().join(", ")));
        }
        format!("{{{}}}", parts.join(", "))
    }
}

pub fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
