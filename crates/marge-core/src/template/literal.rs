//! The value a rendered template's text stands for. The oracle reads the
//! text as a Python literal (`ast.literal_eval`) and keeps the value, but
//! for numbers written in any but the plain way, and text, which stay as
//! printed.

use serde_json::{Map, Number, Value};

/// How deep lists and mappings may nest.
const DEPTH: usize = 32;

/// Why a text gave no value.
enum No {
    /// It is no literal, so it stays text.
    Text,
    /// Python may read it, in a way Marge does not.
    Unknown(&'static str),
}

/// The value `text`, a stripped render, stands for. An error where Python
/// might make something of it that Marge cannot tell or hold.
pub fn value(text: &str) -> Result<Value, String> {
    if let Some(n) = plain_number(text) {
        return n.ok_or_else(|| format!("a number as large as {text:.40} is not implemented"));
    }
    match text {
        "True" => return Ok(Value::Bool(true)),
        "False" => return Ok(Value::Bool(false)),
        "None" => return Ok(Value::Null),
        // Python's Ellipsis, and bytes, which JSON has neither of.
        "..." => return Err("a template that prints `...` is not implemented".into()),
        _ => {}
    }
    let keep = || Ok(Value::String(text.to_string()));
    let bytes = text.len() >= 3 && text.ends_with(['\'', '"']) && {
        let prefix = text.split(['\'', '"']).next().unwrap_or_default().to_ascii_lowercase();
        matches!(prefix.as_str(), "b" | "br" | "rb")
    };
    if bytes {
        return Err("a template that prints Python bytes is not implemented".into());
    }
    let constant = ["True", "False", "None"].iter().find_map(|c| text.strip_prefix(c));
    if constant.is_some_and(|rest| rest.trim_start().starts_with(['#', '\\'])) {
        return Err("a template that prints a Python comment is not implemented".into());
    }
    // Anything else without a bracket in front, or a comma in it, is a
    // name, a text, or a number in another spelling, and stays as printed.
    // A sign or `not` in front of a bracket is an operation, which is no
    // literal.
    if !text.starts_with(['[', '(', '{']) && !text.contains(',') {
        return keep();
    }
    let mut p = Parser { rest: text };
    let parsed = p.item(0).and_then(|first| {
        p.space();
        // `1, 2` is a tuple.
        if p.eat(',') {
            let mut items = vec![first.value()];
            loop {
                p.space();
                if p.rest.is_empty() {
                    return Ok(Parsed::Holds(Value::Array(items)));
                }
                items.push(p.item(0)?.value());
                p.space();
                if !p.rest.is_empty() && !p.eat(',') {
                    return Err(No::Text);
                }
            }
        }
        if p.rest.is_empty() { Ok(first) } else { Err(p.sum()) }
    });
    match parsed {
        // `(1)`: a number or a text in brackets stays as printed.
        Ok(Parsed::Other(v @ (Value::Bool(_) | Value::Null))) => Ok(v),
        Ok(Parsed::Other(_)) | Err(No::Text) => keep(),
        Ok(Parsed::Holds(v)) => Ok(v),
        Err(No::Unknown(what)) => Err(format!("reading {what} in a template's result is not implemented: {text:.80}")),
    }
}

/// A number written plainly, `5`, `-2.50` or `.5`, as the oracle's pattern
/// `[+-]?(?!0\d)\d*(?:\.\d*)?` has it. The inner None is one too large.
fn plain_number(text: &str) -> Option<Option<Value>> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (whole, fraction) = digits.split_once('.').map_or((digits, None), |(w, f)| (w, Some(f)));
    let all = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let any = !whole.is_empty() || fraction.is_some_and(|f| !f.is_empty());
    if !all(whole) || !fraction.is_none_or(all) || !any || (whole.len() > 1 && whole.starts_with('0')) {
        return None;
    }
    Some(match fraction {
        Some(_) => text.parse::<f64>().ok().and_then(Number::from_f64).map(Value::Number),
        None => whole_number(text),
    })
}

fn whole_number(text: &str) -> Option<Value> {
    let text = text.strip_prefix('+').unwrap_or(text);
    text.parse::<i64>().map(Value::from).or_else(|_| text.parse::<u64>().map(Value::from)).ok()
}

enum Parsed {
    /// A list, a tuple or a mapping.
    Holds(Value),
    /// Anything else.
    Other(Value),
}

impl Parsed {
    fn value(self) -> Value {
        match self {
            Parsed::Holds(v) | Parsed::Other(v) => v,
        }
    }
}

struct Parser<'a> {
    rest: &'a str,
}

impl Parser<'_> {
    fn space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\n', '\r', '\u{c}']);
    }

    /// What an operation on what was read means: only a number plus an
    /// imaginary one is a literal.
    fn sum(&self) -> No {
        let sum = self.rest.starts_with(['+', '-']) && self.rest.contains(['j', 'J']);
        if sum { No::Unknown("a complex number") } else { No::Text }
    }

    fn eat(&mut self, c: char) -> bool {
        self.space();
        match self.rest.strip_prefix(c) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn item(&mut self, depth: usize) -> Result<Parsed, No> {
        if depth > DEPTH {
            return Err(No::Unknown("lists this deep"));
        }
        self.space();
        let Some(c) = self.rest.chars().next() else { return Err(No::Text) };
        let parsed = match c {
            '[' => {
                self.eat('[');
                Parsed::Holds(Value::Array(self.items(']', depth)?.0))
            }
            '(' => {
                self.eat('(');
                let (mut items, comma) = self.items(')', depth)?;
                match items.len() {
                    1 if !comma => match items.remove(0) {
                        v @ (Value::Array(_) | Value::Object(_)) => Parsed::Holds(v),
                        v => Parsed::Other(v),
                    },
                    _ => Parsed::Holds(Value::Array(items)),
                }
            }
            '{' => {
                self.eat('{');
                Parsed::Holds(Value::Object(self.pairs(depth)?))
            }
            '\'' | '"' => Parsed::Other(Value::String(self.text(c)?)),
            '#' | '\\' => return Err(No::Unknown("a comment")),
            _ => Parsed::Other(self.word()?),
        };
        self.space();
        // `'a' 'b'` is one text; `1 + 2j` a number.
        match self.rest.chars().next() {
            Some('\'' | '"') if matches!(&parsed, Parsed::Other(Value::String(_))) => Err(No::Unknown("texts side by side")),
            Some('+' | '-') => Err(self.sum()),
            Some('#' | '\\') => Err(No::Unknown("a comment")),
            _ => Ok(parsed),
        }
    }

    /// Items up to `end`, and whether a comma followed the last.
    fn items(&mut self, end: char, depth: usize) -> Result<(Vec<Value>, bool), No> {
        let (mut items, mut comma) = (Vec::new(), false);
        while !self.eat(end) {
            if !items.is_empty() && !comma {
                return Err(No::Text);
            }
            items.push(self.item(depth + 1)?.value());
            comma = self.eat(',');
        }
        Ok((items, comma))
    }

    fn pairs(&mut self, depth: usize) -> Result<Map<String, Value>, No> {
        let mut pairs = Map::new();
        let mut comma = true;
        while !self.eat('}') {
            if !comma {
                return Err(No::Text);
            }
            let key = self.item(depth + 1)?.value();
            if !self.eat(':') {
                // `{1, 2}`; without either it is no literal.
                self.space();
                return Err(if self.rest.starts_with([',', '}']) { No::Unknown("a set") } else { No::Text });
            }
            let v = self.item(depth + 1)?.value();
            let Value::String(key) = key else { return Err(No::Unknown("a mapping with keys other than text")) };
            pairs.insert(key, v);
            comma = self.eat(',');
        }
        Ok(pairs)
    }

    /// A number, `True`, `False` or `None`.
    fn word(&mut self) -> Result<Value, No> {
        let end = self.rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | '+' | '-'))).unwrap_or(self.rest.len());
        // A sign belongs to a number only in front or after its `e`.
        let end = self.rest[..end].char_indices().skip(1)
            .find(|(i, c)| matches!(c, '+' | '-') && !self.rest[..*i].ends_with(['e', 'E']))
            .map_or(end, |(i, _)| i);
        let word = &self.rest[..end];
        let after = &self.rest[end..];
        let v = match word {
            "True" => Value::Bool(true),
            "False" => Value::Bool(false),
            "None" => Value::Null,
            _ => {
                let digits = word.strip_prefix(['+', '-']).unwrap_or(word);
                let starts = digits.strip_prefix('.').unwrap_or(digits).starts_with(|c: char| c.is_ascii_digit());
                if !starts {
                    // A name, unless it begins a text, is a sign before
                    // something else, or is `...`.
                    let odd = after.starts_with(['\'', '"', ' ', '(', '+', '-']) && (digits.is_empty() || after.starts_with(['\'', '"']));
                    return Err(if odd || word.starts_with("...") { No::Unknown("this spelling") } else { No::Text });
                }
                if let Some(n) = plain_number(word) {
                    n.ok_or(No::Unknown("a number this large"))?
                } else if word.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
                    && digits.contains(['e', 'E'])
                    && let Ok(f) = word.parse::<f64>()
                {
                    Value::Number(Number::from_f64(f).ok_or(No::Unknown("a number this large"))?)
                } else {
                    // `0x1f`, `1_000`, `2j` and `00` are numbers to
                    // Python; `7x` and `01` are nothing.
                    let lower = digits.to_ascii_lowercase();
                    let based = [("0x", 16), ("0o", 8), ("0b", 2)].iter().any(|(prefix, base)| {
                        lower.strip_prefix(prefix).is_some_and(|d| d.starts_with(|c: char| c == '_' || c.is_digit(*base)))
                    });
                    let odd = based || lower.contains('_') || lower.ends_with('j') || lower.bytes().all(|b| b == b'0');
                    return Err(if odd { No::Unknown("a number in this spelling") } else { No::Text });
                }
            }
        };
        self.rest = after;
        Ok(v)
    }

    fn text(&mut self, quote: char) -> Result<String, No> {
        let body = &self.rest[1..];
        if body.starts_with(quote) && body[1..].starts_with(quote) {
            return Err(No::Unknown("a text in three quotes"));
        }
        let mut out = String::new();
        let mut chars = body.char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                c if c == quote => {
                    self.rest = &body[i + 1..];
                    return Ok(out);
                }
                '\n' | '\r' => return Err(No::Text),
                '\\' => match chars.next() {
                    Some((_, c @ ('\\' | '\'' | '"'))) => out.push(c),
                    Some((_, 'n')) => out.push('\n'),
                    Some((_, 'r')) => out.push('\r'),
                    Some((_, 't')) => out.push('\t'),
                    Some((_, 'x')) => {
                        let hex: String = chars.by_ref().take(2).map(|(_, c)| c).collect();
                        let valid = hex.len() == 2 && hex.bytes().all(|b| b.is_ascii_hexdigit());
                        match u8::from_str_radix(&hex, 16) {
                            Ok(b) if valid => out.push(char::from(b)),
                            _ => return Err(No::Text),
                        }
                    }
                    _ => return Err(No::Unknown("this escape")),
                },
                c => out.push(c),
            }
        }
        Err(No::Text)
    }
}
