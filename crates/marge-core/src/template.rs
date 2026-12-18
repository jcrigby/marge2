//! Templates: Jinja snippets that turn an MQTT payload into a state, an
//! availability word or a set of attributes.
//!
//! The oracle renders templates with Python's Jinja, so values print the
//! way Python prints them: `True`, `None`, `1.0`, `['a', 1]`.

use std::fmt::Write;

use minijinja::value::{Value, ValueKind};
use minijinja::{Environment, context};

use crate::number::py_repr_float;

/// Check that a template uses only what has been checked against the
/// oracle, with `variables` as the names it may read. See [`translate`].
pub fn vet(source: &str, variables: &[&str]) -> Result<(), String> {
    translate(source, Some(variables)).map(drop)
}

/// Check a template against what has been verified on the oracle, and
/// write it out again for MiniJinja with Python's arithmetic.
///
/// A template may only print expressions built from its variables (any
/// name when `variables` is None), constants, attribute access, `+ - * /`,
/// `a if b else c`, and the filters `int`, `float`, `round`, `join` and
/// `tojson` with constant arguments. Anything else is refused with a
/// message naming it, rather than rendered in a way that might differ from
/// the oracle. Division is written as the `py_div` filter, because
/// MiniJinja's `/` gives `inf` where Python raises.
fn translate(source: &str, variables: Option<&[&str]>) -> Result<String, String> {
    use minijinja::machinery::{WhitespaceConfig, ast, parse};
    let tree = parse(source, "<template>", Default::default(), WhitespaceConfig::default()).map_err(|e| e.to_string())?;

    /// Literals are written the same way in Jinja and MiniJinja only in
    /// their plain forms: `12`, `0`, `2.5`, and strings whose escapes are
    /// `\\`, `\'`, `\"` and `\n`. Anything else is refused.
    fn plain_literal(source: &str, c: &ast::Spanned<ast::Const>) -> Result<(), String> {
        let span = c.span();
        let text = source.get(span.start_offset as usize..span.end_offset as usize).unwrap_or_default();
        let plain = match c.value.kind() {
            ValueKind::Number => {
                let (whole, fraction) = text.split_once('.').unwrap_or((text, "1"));
                let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
                digits(whole) && (whole == "0" || !whole.starts_with('0')) && digits(fraction)
            }
            ValueKind::String => {
                let mut chars = text.chars();
                let mut ok = true;
                while let Some(ch) = chars.next() {
                    if ch == '\\' {
                        ok &= matches!(chars.next(), Some('\\' | '\'' | '"' | 'n'));
                    }
                }
                ok
            }
            _ => true,
        };
        if plain { Ok(()) } else { Err(format!("the literal `{text}` is not implemented; write it plainly")) }
    }

    fn constant(v: &Value) -> Result<String, String> {
        Ok(match v.kind() {
            ValueKind::None => "none".into(),
            ValueKind::Bool => if v.is_true() { "true" } else { "false" }.into(),
            ValueKind::Number if v.is_integer() => v.to_string(),
            ValueKind::Number => format!("{:?}", f64::try_from(v.clone()).map_err(|e| e.to_string())?),
            ValueKind::String => serde_json::to_string(v.as_str().unwrap_or_default()).map_err(|e| e.to_string())?,
            _ => return Err("constant lists and mappings are not implemented".into()),
        })
    }

    /// The arguments a filter may take: how many, and which must be an
    /// integer or one of a set of words. All must be constants.
    fn filter_args(source: &str, name: &str, args: &[ast::CallArg]) -> Result<Vec<String>, String> {
        let max = match name {
            "int" => 2,
            "float" => 1,
            "round" => 3,
            "join" => 1,
            "tojson" => 0,
            _ => return Err(format!("the filter `{name}` is not implemented")),
        };
        if args.len() > max {
            return Err(format!("more than {max} arguments to `{name}` are not implemented"));
        }
        let mut out = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let ast::CallArg::Pos(e) = a else {
                return Err(format!("keyword or spread arguments to `{name}` are not implemented"));
            };
            let (value, text) = match e {
                ast::Expr::Const(c) => {
                    plain_literal(source, c)?;
                    (c.value.clone(), constant(&c.value)?)
                }
                ast::Expr::UnaryOp(u) if matches!(u.op, ast::UnaryOpKind::Neg) => match &u.expr {
                    ast::Expr::Const(c) if c.value.kind() == ValueKind::Number => {
                        plain_literal(source, c)?;
                        let text = format!("(-{})", constant(&c.value)?);
                        let neg = if c.value.is_integer() {
                            Value::from(-i128::try_from(c.value.clone()).map_err(|e| e.to_string())?)
                        } else {
                            Value::from(-f64::try_from(c.value.clone()).map_err(|e| e.to_string())?)
                        };
                        (neg, text)
                    }
                    _ => return Err(format!("arguments to `{name}` other than constants are not implemented")),
                },
                _ => return Err(format!("arguments to `{name}` other than constants are not implemented")),
            };
            let int = || i64::try_from(value.clone()).ok().filter(|_| value.is_integer());
            match (name, i) {
                ("int", 1) if !int().is_some_and(|b| (2..=36).contains(&b)) => {
                    return Err("`int` with a base other than 2 to 36 is not implemented".into());
                }
                ("round", 0) if !int().is_some_and(|p| p >= 0) => {
                    return Err("`round` with a precision other than a whole number from 0 up is not implemented".into());
                }
                ("round", 1) if !matches!(value.as_str(), Some("common" | "ceil" | "floor" | "half")) => {
                    return Err("`round` with a method other than common, ceil, floor or half is not implemented".into());
                }
                _ => {}
            }
            out.push(text);
        }
        Ok(out)
    }

    fn expr(source: &str, e: &ast::Expr, vars: Option<&[&str]>) -> Result<String, String> {
        use ast::Expr::*;
        Ok(match e {
            Var(v) if vars.is_none_or(|vars| vars.contains(&v.id)) => v.id.to_string(),
            Var(v) => return Err(format!("the variable `{}` is not implemented", v.id)),
            Const(c) => {
                plain_literal(source, c)?;
                constant(&c.value)?
            }
            GetAttr(a) => format!("({}).{}", expr(source, &a.expr, vars)?, a.name),
            BinOp(b) => {
                let (l, r) = (expr(source, &b.left, vars)?, expr(source, &b.right, vars)?);
                match b.op {
                    ast::BinOpKind::Add => format!("({l} + {r})"),
                    ast::BinOpKind::Sub => format!("({l} - {r})"),
                    ast::BinOpKind::Mul => format!("({l} * {r})"),
                    ast::BinOpKind::Div => format!("(({l}) | py_div({r}))"),
                    op => return Err(format!("the operator {op:?} is not implemented")),
                }
            }
            IfExpr(i) => {
                let (test, yes) = (expr(source, &i.test_expr, vars)?, expr(source, &i.true_expr, vars)?);
                match &i.false_expr {
                    Some(no) => format!("(({yes}) if ({test}) else ({}))", expr(source, no, vars)?),
                    None => format!("(({yes}) if ({test}))"),
                }
            }
            Filter(f) => {
                let args = filter_args(source, f.name, &f.args)?;
                let Some(input) = &f.expr else { return Err("filter blocks are not implemented".into()) };
                format!("(({}) | {}({}))", expr(source, input, vars)?, f.name, args.join(", "))
            }
            Test(t) => return Err(format!("the test `{}` is not implemented", t.name)),
            Call(_) => return Err("function and method calls are not implemented".into()),
            GetItem(_) => return Err("indexing with [] is not implemented".into()),
            UnaryOp(_) => return Err("`not` and unary minus are not implemented".into()),
            _ => return Err("this kind of expression is not implemented".into()),
        })
    }

    let ast::Stmt::Template(t) = &tree else { return Err("not a template".into()) };
    let mut out = String::new();
    for stmt in &t.children {
        match stmt {
            ast::Stmt::EmitRaw(r) if !["{{", "{%", "{#"].iter().any(|m| r.raw.contains(m)) => out.push_str(r.raw),
            ast::Stmt::EmitRaw(r) => out.push_str(&format!("{{{{ {} }}}}", constant(&Value::from(r.raw))?)),
            ast::Stmt::EmitExpr(e) => out.push_str(&format!("{{{{ {} }}}}", expr(source, &e.expr, variables)?)),
            _ => return Err("template statements ({% ... %}) are not implemented".into()),
        }
    }
    Ok(out)
}

/// The oracle's filters, which follow Python rather than MiniJinja.
mod py {
    use minijinja::value::{Rest, Value, ValueKind};
    use minijinja::{Error, ErrorKind};

    use crate::color::py_round_to;
    use crate::number::py_float;

    fn fail(msg: impl Into<String>) -> Error {
        Error::new(ErrorKind::InvalidOperation, msg.into())
    }

    /// Jinja raises as soon as a filter touches an undefined value, whatever
    /// default the filter was given.
    fn defined(v: &Value) -> Result<(), Error> {
        if v.is_undefined() { Err(fail("the value is undefined")) } else { Ok(()) }
    }

    fn number(v: &Value) -> Option<f64> {
        match v.kind() {
            ValueKind::Bool => Some(if v.is_true() { 1.0 } else { 0.0 }),
            ValueKind::Number => f64::try_from(v.clone()).ok(),
            _ => None,
        }
    }

    /// Python's `float(v)`; None where it raises.
    fn float_of(v: &Value) -> Option<f64> {
        match v.kind() {
            ValueKind::String => py_float(v.as_str()?),
            _ => number(v),
        }
    }

    /// A whole number as a template value, or an error where it is too
    /// large for Marge (Python's integers have no limit).
    fn whole(x: f64) -> Result<Value, Error> {
        if x.abs() < 1.7e38 { Ok(Value::from(x as i128)) } else { Err(fail("integers this large are not implemented")) }
    }

    /// Python's `int(text, base)`; None where it raises.
    fn int_text(text: &str, base: u32) -> Option<Result<Value, Error>> {
        let ascii = crate::number::py_ascii_number(text);
        let s = ascii.trim();
        let (negative, s) = match s.as_bytes().first() {
            Some(b'-') => (true, &s[1..]),
            Some(b'+') => (false, &s[1..]),
            _ => (false, s),
        };
        let prefix = match base {
            16 => ["0x", "0X"],
            8 => ["0o", "0O"],
            2 => ["0b", "0B"],
            _ => ["", ""],
        };
        let s = match prefix.iter().find(|p| !p.is_empty() && s.starts_with(**p)) {
            Some(p) => s[p.len()..].strip_prefix('_').unwrap_or(&s[p.len()..]),
            None => s,
        };
        let b = s.as_bytes();
        if b.is_empty() || b[0] == b'_' || b[b.len() - 1] == b'_' || s.contains("__") {
            return None;
        }
        let mut n: i128 = 0;
        for c in s.chars().filter(|c| *c != '_') {
            let d = c.to_digit(base)?;
            n = match n.checked_mul(base as i128).and_then(|n| n.checked_add(d as i128)) {
                Some(n) => n,
                None => return Some(Err(fail("integers this large are not implemented"))),
            };
        }
        Some(Ok(Value::from(if negative { -n } else { n })))
    }

    /// The oracle's `int`: Jinja's `do_int`, raising when that fails and
    /// no default was given.
    pub fn int(v: &Value, args: Rest<Value>) -> Result<Value, Error> {
        defined(v)?;
        let base = args.get(1).and_then(|b| u32::try_from(b.clone()).ok()).unwrap_or(10);
        let converted = match v.kind() {
            ValueKind::String => match int_text(v.as_str().unwrap_or_default(), base) {
                Some(r) => Some(r?),
                None => match py_float(v.as_str().unwrap_or_default()) {
                    Some(f) if f.is_finite() => Some(whole(f.trunc())?),
                    _ => None,
                },
            },
            ValueKind::Number if v.is_integer() => Some(v.clone()),
            _ => match number(v) {
                Some(f) if f.is_finite() => Some(whole(f.trunc())?),
                _ => None,
            },
        };
        match (converted, args.first()) {
            (Some(n), _) => Ok(n),
            (None, Some(default)) => Ok(default.clone()),
            (None, None) => Err(fail(format!("int got invalid input '{v}' and no default was given"))),
        }
    }

    /// The oracle's `float`.
    pub fn float(v: &Value, args: Rest<Value>) -> Result<Value, Error> {
        defined(v)?;
        match (float_of(v), args.first()) {
            (Some(f), _) => Ok(Value::from(f)),
            (None, Some(default)) => Ok(default.clone()),
            (None, None) => Err(fail(format!("float got invalid input '{v}' and no default was given"))),
        }
    }

    /// The oracle's `round(precision=0, method="common", default)`.
    pub fn round(v: &Value, args: Rest<Value>) -> Result<Value, Error> {
        defined(v)?;
        let precision = args.first().and_then(|p| u32::try_from(p.clone()).ok()).unwrap_or(0);
        let method = args.get(1).and_then(|m| m.as_str().map(str::to_string)).unwrap_or_else(|| "common".into());
        let rounded = float_of(v).and_then(|f| {
            let m = 10f64.powi(precision as i32);
            // `ceil`, `floor` and one-argument `round` give whole numbers,
            // which have no negative zero: the `+ 0.0` drops it.
            let r = match method.as_str() {
                "ceil" => (f * m).ceil() / m + 0.0,
                "floor" => (f * m).floor() / m + 0.0,
                "half" => crate::color::py_round_f64(f * 2.0)? / 2.0 + 0.0,
                _ => py_round_to(f, precision as usize),
            };
            // `ceil`, `floor` and `round` of an infinity raise; `nan` does too.
            if !r.is_finite() && (precision == 0 || method != "common") { None } else { Some(r) }
        });
        match (rounded, args.get(2)) {
            (Some(r), _) if precision == 0 => whole(r),
            (Some(r), _) => Ok(Value::from(r)),
            (None, Some(default)) => Ok(default.clone()),
            (None, None) => Err(fail(format!("round got invalid input '{v}' and no default was given"))),
        }
    }

    /// Python's `a / b`, which raises on a zero divisor.
    pub fn div(a: &Value, b: Value) -> Result<Value, Error> {
        defined(a)?;
        defined(&b)?;
        // Python divides two integers exactly, then rounds once. When both
        // are exact as floats, one float division does the same. (An integer
        // divided by a float is converted first, as here.)
        let inexact = |v: &Value| i128::try_from(v.clone()).is_ok_and(|n| n as f64 as i128 != n);
        let both_integers = a.is_integer() && b.is_integer();
        match (number(a), number(&b)) {
            (Some(_), Some(0.0)) => Err(fail("division by zero")),
            _ if both_integers && (inexact(a) || inexact(&b)) => {
                Err(fail("dividing integers that are not exact as floats is not implemented"))
            }
            (Some(x), Some(y)) => Ok(Value::from(x / y)),
            _ => Err(fail(format!("unsupported operand types for /: '{a}' and '{b}'"))),
        }
    }

    /// Jinja's `join`: each item as Python's `str()` writes it.
    pub fn join(v: &Value, sep: Option<Value>) -> Result<Value, Error> {
        let str_of = |v: &Value| {
            let mut s = String::new();
            super::py_str(v, &mut s, true);
            s
        };
        let sep = sep.as_ref().map(str_of).unwrap_or_default();
        let items: Vec<String> = match v.kind() {
            ValueKind::Undefined => Vec::new(),
            ValueKind::String => v.as_str().unwrap_or_default().chars().map(String::from).collect(),
            ValueKind::Seq | ValueKind::Map | ValueKind::Iterable => v.try_iter()?.map(|i| str_of(&i)).collect(),
            _ => return Err(fail(format!("can only join an iterable, not '{v}'"))),
        };
        Ok(Value::from(items.join(&sep)))
    }

    /// Jinja's `tojson`: Python's `json.dumps(v, sort_keys=True)`, with
    /// `<`, `>`, `&` and `'` escaped. Raises on an undefined value.
    pub fn tojson(v: &Value) -> Result<Value, Error> {
        defined(v)?;
        let mut out = String::new();
        dumps(v, &mut out)?;
        let out = out.replace('<', "\\u003c").replace('>', "\\u003e").replace('&', "\\u0026").replace('\'', "\\u0027");
        Ok(Value::from_safe_string(out))
    }

    /// Python's `json.dumps` with its defaults: `", "` and `": "` between
    /// items, every character outside printable ASCII escaped.
    fn dumps(v: &Value, out: &mut String) -> Result<(), Error> {
        use std::fmt::Write;
        match v.kind() {
            ValueKind::None | ValueKind::Undefined => out.push_str("null"),
            ValueKind::Bool => out.push_str(if v.is_true() { "true" } else { "false" }),
            ValueKind::Number if v.is_integer() => out.push_str(&v.to_string()),
            ValueKind::Number => {
                let f = f64::try_from(v.clone())?;
                match f {
                    f if f.is_nan() => out.push_str("NaN"),
                    f if f == f64::INFINITY => out.push_str("Infinity"),
                    f if f == f64::NEG_INFINITY => out.push_str("-Infinity"),
                    f => out.push_str(&crate::number::py_repr_float(f)),
                }
            }
            ValueKind::String => {
                out.push('"');
                for c in v.as_str().unwrap_or_default().chars() {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        '\u{8}' => out.push_str("\\b"),
                        '\u{c}' => out.push_str("\\f"),
                        ' '..='~' => out.push(c),
                        c => {
                            let mut units = [0u16; 2];
                            for u in c.encode_utf16(&mut units) {
                                let _ = write!(out, "\\u{u:04x}");
                            }
                        }
                    }
                }
                out.push('"');
            }
            ValueKind::Seq | ValueKind::Iterable => {
                out.push('[');
                for (i, item) in v.try_iter()?.enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    dumps(&item, out)?;
                }
                out.push(']');
            }
            ValueKind::Map => {
                let mut keys: Vec<Value> = v.try_iter()?.collect();
                if !keys.iter().all(|k| k.kind() == ValueKind::String) {
                    return Err(fail("tojson of a mapping with keys other than text is not implemented"));
                }
                keys.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    dumps(k, out)?;
                    out.push_str(": ");
                    dumps(&v.get_item(k)?, out)?;
                }
                out.push('}');
            }
            _ => return Err(fail(format!("tojson of '{v}' is not implemented"))),
        }
        Ok(())
    }
}

/// Compiled templates, keyed by the entity that owns them, so a message
/// costs a render and never a parse.
pub struct Templates {
    env: Environment<'static>,
}

impl Default for Templates {
    fn default() -> Self {
        // `Environment::default()` is empty; `new()` carries the standard filters.
        let mut env = Environment::new();
        env.add_filter("int", py::int);
        env.add_filter("float", py::float);
        env.add_filter("round", py::round);
        env.add_filter("join", py::join);
        env.add_filter("tojson", py::tojson);
        env.add_filter("py_div", py::div);
        env.set_formatter(|out, _state, value| {
            let mut text = String::new();
            py_str(value, &mut text, true);
            out.write_str(&text).map_err(minijinja::Error::from)
        });
        Templates { env }
    }
}

/// Python's `repr()` of a string: single quotes unless the text has a single
/// quote and no double quote.
fn py_repr_str(s: &str, out: &mut String) {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
}

/// Python's `str()` of a value at the top level, `repr()` inside containers.
fn py_str(v: &Value, out: &mut String, top: bool) {
    match v.kind() {
        ValueKind::Undefined => {}
        ValueKind::None => out.push_str("None"),
        ValueKind::Bool => out.push_str(if v.is_true() { "True" } else { "False" }),
        ValueKind::Number if !v.is_integer() => match f64::try_from(v.clone()) {
            Ok(f) => out.push_str(&py_repr_float(f)),
            Err(_) => out.push_str(&v.to_string()),
        },
        ValueKind::String => match v.as_str() {
            Some(s) if top => out.push_str(s),
            Some(s) => py_repr_str(s, out),
            None => out.push_str(&v.to_string()),
        },
        ValueKind::Seq => {
            out.push('[');
            if let Ok(items) = v.try_iter() {
                for (i, item) in items.enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    py_str(&item, out, false);
                }
            }
            out.push(']');
        }
        ValueKind::Map => {
            out.push('{');
            if let Ok(keys) = v.try_iter() {
                for (i, key) in keys.enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    py_str(&key, out, false);
                    out.push_str(": ");
                    py_str(&v.get_item(&key).unwrap_or(Value::UNDEFINED), out, false);
                }
            }
            out.push('}');
        }
        _ => out.push_str(&v.to_string()),
    }
}

impl Templates {
    /// Compile `source` under `key`, replacing any previous template.
    pub fn set(&mut self, key: &str, source: &str) -> Result<(), String> {
        let source = translate(source, None)?;
        self.env.add_template_owned(key.to_string(), source).map_err(|e| e.to_string())
    }

    /// Whether `source` compiles, without keeping it.
    pub fn check(&self, source: &str) -> Result<(), String> {
        let source = translate(source, None)?;
        self.env.template_from_str(&source).map(|_| ()).map_err(|e| e.to_string())
    }

    /// Render a command template: `value` is what would be sent without
    /// the template, and `vars` the call's other variables, such as the
    /// entity id or a colour's channels. The result is stripped of
    /// surrounding whitespace.
    pub fn render_command(&self, key: &str, value: serde_json::Value, vars: serde_json::Map<String, serde_json::Value>) -> Result<String, String> {
        let tmpl = self.env.get_template(key).map_err(|e| e.to_string())?;
        let mut all = vars;
        all.insert("value".into(), value);
        let out = tmpl.render(Value::from_serialize(&all)).map_err(|e| e.to_string())?;
        Ok(out.trim_matches(crate::number::py_is_space).to_string())
    }

    pub fn remove(&mut self, key: &str) {
        self.env.remove_template(key);
    }

    /// Render with `value` set to the payload and, only when the payload is
    /// valid JSON, `value_json` set to the parsed document. A template that
    /// reaches into `value_json` on a non-JSON payload is an error. The
    /// result is stripped of surrounding whitespace.
    pub fn render_value(&self, key: &str, payload: &str) -> Result<String, String> {
        let tmpl = self.env.get_template(key).map_err(|e| e.to_string())?;
        let ctx = match serde_json::from_str::<serde_json::Value>(payload) {
            Ok(json) => context! { value => payload, value_json => json },
            Err(_) => context! { value => payload },
        };
        let out = tmpl.render(ctx).map_err(|e| e.to_string())?;
        let trimmed = out.trim_matches(crate::number::py_is_space);
        Ok(if trimmed.len() == out.len() { out } else { trimmed.to_string() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn render(src: &str, payload: &str) -> Result<String, String> {
        let mut t = Templates::default();
        t.set("k", src)?;
        t.render_value("k", payload)
    }

    /// Where Marge refuses to render what the oracle renders. Dividing two
    /// integers that are not exact as floats needs Python's exact division.
    const KNOWN: [(&str, &str); 3] = [
        ("{{ value | int(0) / 4 }}", "99999999999999999999"),
        ("{{ value_json.a / 3 }}", "{\"a\": 9007199254740993}"),
        ("{{ 10 / value | int(1) }}", "99999999999999999999"),
    ];

    /// Every vector whose template `vet` accepts renders as on the oracle;
    /// an error on one side is an error on the other.
    #[test]
    fn templates_render_as_on_the_oracle() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../tests/data/template_vectors.json")).unwrap();
        assert_eq!(v["home_assistant"], crate::HA_VERSION, "vectors are from another release; regenerate them");
        let (mut checked, mut wrong) = (0, Vec::new());
        for row in v["value"].as_array().unwrap() {
            let (src, payload, want) = (row[0].as_str().unwrap(), row[1].as_str().unwrap(), row[2].as_str());
            if vet(src, &["value", "value_json"]).is_err() {
                continue;
            }
            checked += 1;
            let got = render(src, payload).ok();
            if got.is_none() && KNOWN.contains(&(src, payload)) {
                continue;
            }
            if got.as_deref() != want {
                wrong.push(format!("{src} with {payload:?}: oracle {want:?}, Marge {got:?}"));
            }
        }
        for row in v["command"].as_array().unwrap() {
            let (src, value, vars, want) = (row[0].as_str().unwrap(), &row[1], &row[2], row[3].as_str());
            let mut names = vec!["value"];
            names.extend(vars.as_object().unwrap().keys().map(String::as_str));
            if vet(src, &names).is_err() {
                continue;
            }
            checked += 1;
            let mut t = Templates::default();
            t.set("k", src).unwrap();
            let got = t.render_command("k", value.clone(), vars.as_object().unwrap().clone()).ok();
            if got.as_deref() != want {
                wrong.push(format!("{src} with {value}: oracle {want:?}, Marge {got:?}"));
            }
        }
        assert!(wrong.is_empty(), "{} of {checked} differ:\n{}", wrong.len(), wrong.join("\n"));
        assert!(checked > 500, "only {checked} vectors checked");
    }

    #[test]
    fn json_fields() {
        assert_eq!(render("{{ value_json.temperature }}", r#"{"temperature": 18.4}"#).unwrap(), "18.4");
        assert_eq!(render("{{ value_json.missing }}", r#"{"temperature": 18.4}"#).unwrap(), "");
        assert!(render("{{ value_json.temperature }}", "garbage").is_err());
    }

    #[test]
    fn raw_value() {
        assert_eq!(render("{{ value | int + 1 }}", "7").unwrap(), "8");
        assert_eq!(render("  {{ value }}\n", " padded ").unwrap(), "padded");
    }

    /// Each expected string was seen as a sensor state on the oracle.
    #[test]
    fn values_print_the_way_python_prints_them() {
        for (json, want) in [
            ("true", "True"), ("false", "False"), ("null", "None"), ("1.0", "1.0"), ("1", "1"), ("1e21", "1e+21"),
            ("12345678901234567890", "12345678901234567890"), ("\"plain\"", "plain"),
            (r#"[1, "a", true, null, 2.5, "it's"]"#, r#"[1, 'a', True, None, 2.5, "it's"]"#),
            (r#"{"k": "v", "n": null, "list": [1.0]}"#, "{'k': 'v', 'n': None, 'list': [1.0]}"),
        ] {
            assert_eq!(render("{{ value_json.v }}", &format!("{{\"v\": {json}}}")).unwrap(), want, "{json}");
        }
    }

    #[test]
    fn only_verified_constructs_are_accepted() {
        let vars = &["value", "value_json"];
        for ok in ["{{ value }}", "{{ value_json.a.b }}", "{{ value | int + 1 }}", "{{ value_json.c | join(',') }}",
                   "{{ (value / 2) | int }}", "{{ 'ON' if value_json.on else 'OFF' }}", "K{{ value }}x",
                   "{{ value_json.meta | tojson }}", "{{ value_json.level * 2 - 1 }}", "{{ value | float(0) }}",
                   "{{ value | round(2, 'floor', -1) }}", "{{ value | int(0, 16) }}", "{{ value | round }}"] {
            assert!(vet(ok, vars).is_ok(), "{ok}: {:?}", vet(ok, vars));
        }
        for (bad, why) in [
            ("{{ value | regex_replace('a', 'b') }}", "regex_replace"), ("{{ this.state }}", "this"),
            ("{{ entity_id }}", "entity_id"), ("{{ states('sensor.x') }}", "calls"), ("{{ value_json['a'] }}", "[]"),
            ("{% if value %}x{% endif %}", "statements"), ("{{ value is defined }}", "defined"),
            ("{{ value ~ 'x' }}", "operator"), ("{{ value | round(-1) }}", "precision"), ("{{ value ", ""),
            ("{{ value | round(1, 'up') }}", "method"), ("{{ value | int(0, 1) }}", "base"),
            ("{{ value | int(value) }}", "constants"), ("{{ value | tojson(2) }}", "arguments"),
            ("{{ value | join(',', 'x') }}", "arguments"), ("{{ -value }}", "unary"),
            ("{{ value | int(default=0) }}", "keyword"),
        ] {
            let err = vet(bad, vars).unwrap_err();
            assert!(err.contains(why), "{bad}: {err}");
        }
    }

    #[test]
    fn tojson_gives_json_back() {
        let out = render("{{ value_json.meta | tojson }}", r#"{"meta": {"lq": 12, "ok": true, "t": "it's"}}"#).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap(), serde_json::json!({"lq": 12, "ok": true, "t": "it's"}));
    }

    #[test]
    fn check_reports_syntax_errors_and_keeps_nothing() {
        let t = Templates::default();
        assert!(t.check("{{ value }}").is_ok());
        assert!(t.check("{{ value").is_err());
    }

    proptest! {
        /// Whatever arrives, rendering returns or fails; it never panics, and
        /// the result never has surrounding whitespace.
        #[test]
        fn rendering_is_total(payload in "\\PC{0,40}|\\{\"v\": ?(-?[0-9]{1,20}(\\.[0-9]{1,5})?|true|null|\"\\PC{0,8}\"|\\[[0-9, ]{0,10}\\])\\}") {
            if let Ok(out) = render("{{ value_json.v }}", &payload) {
                prop_assert_eq!(out.trim(), out.as_str());
            }
        }
    }
}
