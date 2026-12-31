//! Templates: Jinja snippets that turn an MQTT payload into a state, an
//! availability word or a set of attributes.
//!
//! The oracle renders templates with Python's Jinja, so values print the
//! way Python prints them: `True`, `None`, `1.0`, `['a', 1]`.

use std::fmt::Write;
use std::sync::Arc;

use minijinja::value::{Value, ValueKind};
use minijinja::{Environment, context};

use crate::number::py_repr_float;

pub mod home;
pub mod literal;

use home::Home;

/// The longest template accepted. Zigbee2MQTT's longest is under 500 bytes.
pub const MAX_TEMPLATE_LEN: usize = 4096;

/// The most unary operators accepted in a row.
const MAX_UNARY_RUN: usize = 8;
/// How deep a template may nest, in brackets as written and in the tree
/// translated: far beyond any real one, and shallow enough for any thread's
/// stack. Below the limit MiniJinja's parser keeps on the translated source
/// (an attribute or `+` chain of 38), so this message is the one given.
const MAX_DEPTH: usize = 32;

/// Fuel budget per template render, bounding nested `{% for %}` loops that
/// produce no output.
const MAX_TEMPLATE_FUEL: u64 = 100_000;

/// The names a template may read.
#[derive(Clone, Copy)]
struct Scope<'a> {
    /// Its variables; any name (except `refused`) when None.
    variables: Option<&'a [&'a str]>,
    /// Variable names explicitly refused even when `variables` is None.
    refused: &'a [&'a str],
    /// Whether it may read entities' states and the time (see [`home`]).
    home: bool,
}

/// Check that a template uses only what has been checked against the
/// oracle, with `variables` as the names it may read. See [`translate`].
pub fn vet(source: &str, variables: &[&str]) -> Result<(), String> {
    translate(source, Scope { variables: Some(variables), refused: &[], home: false }).map(drop)
}

/// Check a template of an automation's, which may read `trigger`, the
/// states of entities and the time.
pub fn vet_in_automation(source: &str) -> Result<(), String> {
    vet_in_automation_with(source, &["trigger"])
}

/// Check a template of an automation's with an explicit list of variable names
/// in scope (`trigger`, declared `variables:`, and `repeat` inside loops).
pub fn vet_in_automation_with(source: &str, variables: &[&str]) -> Result<(), String> {
    let source = translate(source, Scope { variables: Some(variables), refused: &[], home: true })?;
    // Without the filters: compiling looks none up.
    Environment::empty().template_from_str(&source).map(drop).map_err(|e| e.to_string())
}

/// Check a template of a script's, which may read arbitrary call-time variables
/// and the home's states/time, while still loudly refusing internal/unimplemented
/// built-in variables (`this`, `trigger`, `states`, `context`, and `repeat` outside a loop).
pub fn vet_in_script(source: &str, allow_repeat: bool) -> Result<(), String> {
    let refused: &[&str] = if allow_repeat {
        &["this", "trigger", "states", "context"]
    } else {
        &["this", "trigger", "states", "context", "repeat"]
    };
    let source = translate(source, Scope { variables: None, refused, home: true })?;
    Environment::empty().template_from_str(&source).map(drop).map_err(|e| e.to_string())
}

/// Whether the oracle reads `text` as a template rather than as it is.
pub fn is_template(text: &str) -> bool {
    text.contains("{{") || text.contains("{%") || text.contains("{#")
}

/// Check a template against what has been verified on the oracle, and
/// write it out again for MiniJinja with Python's arithmetic.
///
/// A template may only print expressions built from its variables (any
/// name when `variables` is None), constants, `.name` and `[constant]`
/// lookups, lists, `+ - * / ~`, comparisons (one at a time), `in`, `and`,
/// `or`, `not`, `is defined` and `is none`, `a if b else c`, the filters
/// in `filter_args` with constant arguments, and the methods in
/// `METHODS`, and, where the scope allows it, the functions in [`home`],
/// inside `{% if %}` / `{% elif %}` /
/// `{% else %}` blocks. Anything else is refused with a message naming it,
/// rather than rendered in a way that might differ from the oracle.
/// Operators and lookups whose meaning differs between MiniJinja and
/// Python's Jinja are written as `py_*` filters: arithmetic follows
/// Python's types (`/` raises on zero, text times a float raises), and
/// Jinja's lookups reach Python attributes.
fn translate(source: &str, variables: Scope) -> Result<String, String> {
    use minijinja::machinery::{WhitespaceConfig, ast, parse};
    // MiniJinja parses a chain of lookups or filters in a loop, into a tree
    // as deep as the chain, which is then dropped by recursion. Bounding the
    // source bounds that depth.
    if source.len() > MAX_TEMPLATE_LEN {
        return Err(format!("templates longer than {MAX_TEMPLATE_LEN} bytes are not implemented"));
    }
    // It recurses for each bracket too, up to a bound of its own that takes
    // more stack than a thread has where calls are nested, in a debug build.
    let mut open = 0usize;
    // The parser also recurses once per unary operator (`-`, `+`, `not`)
    // without the depth guard it keeps for brackets, so a long run of them
    // would overflow the stack before any check of the tree.
    let mut run = 0;
    for token in minijinja::machinery::tokenize(source, false, Default::default(), WhitespaceConfig::default()) {
        let Ok((token, _)) = token else { break }; // parsing reports the error
        use minijinja::machinery::Token;
        match token {
            Token::ParenOpen | Token::BracketOpen | Token::BraceOpen => open += 1,
            Token::ParenClose | Token::BracketClose | Token::BraceClose => open = open.saturating_sub(1),
            _ => {}
        }
        if open > MAX_DEPTH {
            return Err(format!("templates nested deeper than {MAX_DEPTH} are not implemented"));
        }
        let unary = matches!(token, Token::Minus | Token::Plus | Token::Ident("not"));
        run = if unary { run + 1 } else { 0 };
        if run > MAX_UNARY_RUN {
            return Err(format!("more than {MAX_UNARY_RUN} signs or `not`s in a row are not implemented"));
        }
    }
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
            ValueKind::Seq => {
                let items = v.try_iter().map_err(|e| e.to_string())?.map(|i| constant(&i)).collect::<Result<Vec<_>, _>>()?;
                format!("[{}]", items.join(", "))
            }
            _ => return Err("constant mappings are not implemented".into()),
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
            "default" => 2,
            "string" => 0,
            "truncate" => 4,
            "lower" | "upper" | "trim" | "length" | "count" | "list" => 0,
            _ => return Err(format!("the filter `{name}` is not implemented")),
        };
        if args.len() > max {
            return Err(format!("more than {max} arguments to `{name}` are not implemented"));
        }
        let (mut out, mut values) = (Vec::new(), Vec::new());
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
            match (name, i) {
                ("default", 1) | ("truncate", 1) if value.kind() != ValueKind::Bool => {
                    return Err(format!("argument {} to `{name}` other than true or false is not implemented", i + 1));
                }
                ("truncate", 0 | 3) if !int().is_some_and(|n| n >= 0) => {
                    return Err("`truncate` with a length or leeway other than a whole number from 0 up is not implemented".into());
                }
                ("truncate", 2) if value.kind() != ValueKind::String => {
                    return Err("`truncate` with an ending other than text is not implemented".into());
                }
                _ => {}
            }
            values.push(value);
            out.push(text);
        }
        if name == "truncate" {
            // Jinja asserts that the length leaves room for the ending.
            let length = values.first().and_then(|v| i64::try_from(v.clone()).ok()).unwrap_or(255);
            let end = values.get(2).and_then(|v| v.as_str().map(|s| s.chars().count())).unwrap_or(3);
            if length < end as i64 {
                return Err("`truncate` with a length shorter than its ending is not implemented".into());
            }
        }
        Ok(out)
    }

    fn deep_enough(depth: usize) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err(format!("templates nested deeper than {MAX_DEPTH} are not implemented"));
        }
        Ok(())
    }

    #[derive(Clone)]
    struct ScopeState<'a> {
        variables: Option<Vec<String>>,
        refused: &'a [&'a str],
        home: bool,
        in_loop: bool,
    }

    impl ScopeState<'_> {
        fn allow(&mut self, name: &str) {
            if let Some(vars) = &mut self.variables
                && !vars.iter().any(|existing| existing == name)
            {
                vars.push(name.to_string());
            }
        }

        fn merge_from(&mut self, other: &Self) {
            if let (Some(dst), Some(src)) = (&mut self.variables, &other.variables) {
                for name in src {
                    if !dst.iter().any(|existing| existing == name) {
                        dst.push(name.clone());
                    }
                }
            }
        }

        fn check_target(&self, target: &ast::Expr, what: &str) -> Result<String, String> {
            match target {
                ast::Expr::Var(v)
                    if !v.id.starts_with('_')
                        && !self.refused.contains(&v.id)
                        && v.id != "loop"
                        && (!self.home || (v.id != "states" && !home::FUNCTIONS.iter().any(|(f, _)| *f == v.id))) =>
                {
                    Ok(v.id.to_string())
                }
                ast::Expr::Var(v) => Err(format!("{what} target `{}` is not implemented", v.id)),
                _ => Err(format!("{what} target other than a single variable name is not implemented")),
            }
        }
    }

    const LOOP_ATTRS: [&str; 9] =
        ["index", "index0", "revindex", "revindex0", "first", "last", "length", "depth", "depth0"];

    fn expr(source: &str, depth: usize, e: &ast::Expr, vars: &ScopeState) -> Result<String, String> {
        deep_enough(depth)?;
        use ast::Expr::*;
        Ok(match e {
            Var(v)
                if !v.id.starts_with('_')
                    && v.id != "loop"
                    && !vars.refused.contains(&v.id)
                    && vars.variables.as_ref().is_none_or(|list| list.iter().any(|x| x == v.id)) =>
            {
                v.id.to_string()
            }
            Var(v) => return Err(format!("the variable `{}` is not implemented", v.id)),
            Const(c) => {
                plain_literal(source, c)?;
                constant(&c.value)?
            }
            // `loop.index`, `loop.first`, etc. inside a `{% for %}` loop.
            GetAttr(a) if vars.in_loop && matches!(&a.expr, Var(v) if v.id == "loop") => {
                if !LOOP_ATTRS.contains(&a.name) {
                    return Err(format!("`loop.{}` is not implemented", a.name));
                }
                format!("loop.{}", a.name)
            }
            // `states.light.lamp`: one entity, by its id.
            GetAttr(a) if vars.home && matches!(&a.expr, GetAttr(d) if matches!(&d.expr, Var(v) if v.id == "states")) => {
                let GetAttr(domain) = &a.expr else { unreachable!() };
                let id = format!("{}.{}", domain.name, a.name);
                if !crate::valid_entity_id(&id) {
                    return Err(format!("`states.{id}` does not name an entity"));
                }
                format!("_state({})", constant(&Value::from(id))?)
            }
            GetAttr(a) if a.name.starts_with('_') => return Err(format!("the name `{}` is not implemented", a.name)),
            GetAttr(a) => format!("(({}) | py_attr({}))", expr(source, depth + 1, &a.expr, vars)?, constant(&Value::from(a.name))?),
            GetItem(g) => {
                let key = match &g.subscript_expr {
                    Const(c) if c.value.as_str().is_some_and(|k| !k.starts_with('_')) || c.value.is_integer() => {
                        plain_literal(source, c)?;
                        constant(&c.value)?
                    }
                    UnaryOp(u) if matches!(u.op, ast::UnaryOpKind::Neg) => match &u.expr {
                        Const(c) if c.value.is_integer() => {
                            plain_literal(source, c)?;
                            format!("(-{})", constant(&c.value)?)
                        }
                        _ => return Err("indexing with [] other than by a constant is not implemented".into()),
                    },
                    _ => return Err("indexing with [] other than by a constant text or whole number is not implemented".into()),
                };
                format!("(({}) | py_item({key}))", expr(source, depth + 1, &g.expr, vars)?)
            }
            BinOp(b) => {
                let (l, r) = (expr(source, depth + 1, &b.left, vars)?, expr(source, depth + 1, &b.right, vars)?);
                match b.op {
                    ast::BinOpKind::Add => format!("(({l}) | py_add({r}))"),
                    ast::BinOpKind::Sub => format!("(({l}) | py_sub({r}))"),
                    ast::BinOpKind::Mul => format!("(({l}) | py_mul({r}))"),
                    ast::BinOpKind::Div => format!("(({l}) | py_div({r}))"),
                    ast::BinOpKind::In => format!("(({r}) | py_in({l}))"),
                    ast::BinOpKind::Eq => format!("(({l}) | py_eq({r}))"),
                    ast::BinOpKind::Ne => format!("(not (({l}) | py_eq({r})))"),
                    ast::BinOpKind::Lt => format!("(({l}) | py_order({r}, '<'))"),
                    ast::BinOpKind::Lte => format!("(({l}) | py_order({r}, '<='))"),
                    ast::BinOpKind::Gt => format!("(({l}) | py_order({r}, '>'))"),
                    ast::BinOpKind::Gte => format!("(({l}) | py_order({r}, '>='))"),
                    // Both give one of their sides, as MiniJinja's do but
                    // when it works them out while compiling, which a
                    // filter keeps it from.
                    ast::BinOpKind::ScAnd => format!("((({l}) | py_same) and ({r}))"),
                    ast::BinOpKind::ScOr => format!("((({l}) | py_same) or ({r}))"),
                    ast::BinOpKind::Concat => format!("(({l}) | py_concat({r}))"),
                    op => return Err(format!("the operator {op:?} is not implemented")),
                }
            }
            IfExpr(i) => {
                let (test, yes) = (expr(source, depth + 1, &i.test_expr, vars)?, expr(source, depth + 1, &i.true_expr, vars)?);
                match &i.false_expr {
                    Some(no) => format!("(({yes}) if ({test}) else ({}))", expr(source, depth + 1, no, vars)?),
                    None => format!("(({yes}) if ({test}))"),
                }
            }
            Filter(f) => {
                let args = filter_args(source, f.name, &f.args)?;
                let Some(input) = &f.expr else { return Err("filter blocks are not implemented".into()) };
                format!("(({}) | {}({}))", expr(source, depth + 1, input, vars)?, f.name, args.join(", "))
            }
            Test(t) if matches!(&t.expr, Test(_)) || matches!(&t.expr, UnaryOp(u) if matches!(&u.expr, Test(_))) => {
                return Err("a test of a test is not implemented".into());
            }
            Test(t) if t.args.is_empty() && matches!(t.name, "defined" | "undefined" | "none") => {
                format!("(({}) is {})", expr(source, depth + 1, &t.expr, vars)?, t.name)
            }
            Test(t) => return Err(format!("the test `{}` is not implemented", t.name)),
            Call(c) => {
                let mut args = Vec::new();
                for a in &c.args {
                    let ast::CallArg::Pos(a) = a else {
                        return Err("keyword or spread arguments to a function or method are not implemented".into());
                    };
                    args.push(expr(source, depth + 1, a, vars)?);
                }
                match &c.expr {
                    Var(f) if vars.home => {
                        let Some((_, count)) = home::FUNCTIONS.iter().find(|(name, _)| *name == f.id) else {
                            return Err(format!("the function `{}` is not implemented", f.id));
                        };
                        if args.len() != *count {
                            return Err(format!("`{}` with other than {count} arguments is not implemented", f.id));
                        }
                        format!("_{}({})", f.id, args.join(", "))
                    }
                    GetAttr(m) => {
                        let Some((_, counts)) = py::METHODS.iter().find(|(name, _)| *name == m.name) else {
                            return Err(format!("the method `{}` is not implemented", m.name));
                        };
                        if !counts.contains(&args.len()) {
                            return Err(format!("the method `{}` with {} arguments is not implemented", m.name, args.len()));
                        }
                        args.insert(0, constant(&Value::from(m.name))?);
                        format!("(({}) | py_call({}))", expr(source, depth + 1, &m.expr, vars)?, args.join(", "))
                    }
                    _ => return Err("function calls are not implemented here".into()),
                }
            }
            List(l) => {
                let items = l.items.iter().map(|i| expr(source, depth + 1, i, vars)).collect::<Result<Vec<_>, _>>()?;
                format!("[{}]", items.join(", "))
            }
            UnaryOp(u) if matches!(u.op, ast::UnaryOpKind::Not) => format!("(not ({}))", expr(source, depth + 1, &u.expr, vars)?),
            UnaryOp(_) => return Err("unary minus is not implemented".into()),
            Compare(_) => return Err("comparisons in a chain are not implemented".into()),
            _ => return Err("this kind of expression is not implemented".into()),
        })
    }

    fn stmts(source: &str, depth: usize, body: &[ast::Stmt], vars: &mut ScopeState, out: &mut String) -> Result<(), String> {
        deep_enough(depth)?;
        for stmt in body {
            match stmt {
                // Raw text that could open a tag, or join the `{` of the tag
                // written after it, is written as a quoted constant.
                ast::Stmt::EmitRaw(r) if !["{{", "{%", "{#"].iter().any(|m| r.raw.contains(m)) && !r.raw.ends_with('{') => {
                    out.push_str(r.raw)
                }
                ast::Stmt::EmitRaw(r) => out.push_str(&format!("{{{{ {} }}}}", constant(&Value::from(r.raw))?)),
                ast::Stmt::EmitExpr(e) => out.push_str(&format!("{{{{ {} }}}}", expr(source, depth + 1, &e.expr, vars)?)),
                ast::Stmt::IfCond(i) => {
                    out.push_str(&format!("{{% if {} %}}", expr(source, depth + 1, &i.expr, vars)?));
                    let mut tb = vars.clone();
                    stmts(source, depth + 1, &i.true_body, &mut tb, out)?;
                    let mut fb = vars.clone();
                    if !i.false_body.is_empty() {
                        out.push_str("{% else %}");
                        stmts(source, depth + 1, &i.false_body, &mut fb, out)?;
                    }
                    out.push_str("{% endif %}");
                    vars.merge_from(&tb);
                    vars.merge_from(&fb);
                }
                ast::Stmt::Set(s) => {
                    let name = vars.check_target(&s.target, "set")?;
                    let rhs = expr(source, depth + 1, &s.expr, vars)?;
                    out.push_str(&format!("{{% set {name} = {rhs} %}}"));
                    vars.allow(&name);
                }
                ast::Stmt::ForLoop(f) => {
                    if f.recursive || f.filter_expr.is_some() {
                        return Err("recursive or filtered `for` loops are not implemented".into());
                    }
                    let name = vars.check_target(&f.target, "for")?;
                    let iter = expr(source, depth + 1, &f.iter, vars)?;
                    out.push_str(&format!("{{% for {name} in ({iter} | py_iter) %}}"));
                    let mut body_vars = vars.clone();
                    body_vars.in_loop = true;
                    body_vars.allow(&name);
                    stmts(source, depth + 1, &f.body, &mut body_vars, out)?;
                    if !f.else_body.is_empty() {
                        out.push_str("{% else %}");
                        let mut else_vars = vars.clone();
                        stmts(source, depth + 1, &f.else_body, &mut else_vars, out)?;
                    }
                    out.push_str("{% endfor %}");
                }
                _ => return Err("template statements other than if, elif, else, set and for are not implemented".into()),
            }
        }
        Ok(())
    }

    let ast::Stmt::Template(t) = &tree else { return Err("not a template".into()) };
    let mut state = ScopeState {
        variables: variables.variables.map(|v| v.iter().map(|s| (*s).to_string()).collect()),
        refused: variables.refused,
        home: variables.home,
        in_loop: false,
    };
    let mut out = String::new();
    stmts(source, 0, &t.children, &mut state, &mut out)?;
    Ok(out)
}

/// The oracle's filters, which follow Python rather than MiniJinja.
mod py {
    /// The public attributes of the Python types a JSON value becomes, as
    /// the oracle's Python lists them (checked against the vectors file).
    pub(super) const ATTRIBUTES: [(&str, &[&str]); 6] = [
        ("dict", &["clear", "copy", "fromkeys", "get", "items", "keys", "pop", "popitem", "setdefault", "update", "values"]),
        ("list", &["append", "clear", "copy", "count", "extend", "index", "insert", "pop", "remove", "reverse", "sort"]),
        ("str", &["capitalize", "casefold", "center", "count", "encode", "endswith", "expandtabs", "find", "format", "format_map", "index", "isalnum", "isalpha", "isascii", "isdecimal", "isdigit", "isidentifier", "islower", "isnumeric", "isprintable", "isspace", "istitle", "isupper", "join", "ljust", "lower", "lstrip", "maketrans", "partition", "removeprefix", "removesuffix", "replace", "rfind", "rindex", "rjust", "rpartition", "rsplit", "rstrip", "split", "splitlines", "startswith", "strip", "swapcase", "title", "translate", "upper", "zfill"]),
        ("int", &["as_integer_ratio", "bit_count", "bit_length", "conjugate", "denominator", "from_bytes", "imag", "is_integer", "numerator", "real", "to_bytes"]),
        ("float", &["as_integer_ratio", "conjugate", "from_number", "fromhex", "hex", "imag", "is_integer", "real"]),
        ("bool", &["as_integer_ratio", "bit_count", "bit_length", "conjugate", "denominator", "from_bytes", "imag", "is_integer", "numerator", "real", "to_bytes"]),
    ];

    /// The Python type of a value, for its attributes.
    fn python_type(v: &Value) -> Option<&'static str> {
        Some(match v.kind() {
            ValueKind::Map => "dict",
            ValueKind::Seq => "list",
            ValueKind::String => "str",
            ValueKind::Bool => "bool",
            ValueKind::Number if v.is_integer() => "int",
            ValueKind::Number => "float",
            _ => return None,
        })
    }

    /// The Python attribute of `v` named `name`, where Jinja would find one.
    /// The numbers' data attributes have values; every other attribute is
    /// a bound method, which prints with a memory address, so Marge refuses
    /// to render it.
    fn attribute(v: &Value, name: &str) -> Result<Option<Value>, Error> {
        let Some(t) = python_type(v) else { return Ok(None) };
        let attrs = ATTRIBUTES.iter().find(|(k, _)| *k == t).map(|(_, a)| *a).unwrap_or_default();
        if !attrs.contains(&name) {
            return Ok(None);
        }
        // bool is a subclass of int: True.real is 1.
        let int = |v: &Value| if v.kind() == ValueKind::Bool { Value::from(v.is_true() as i64) } else { v.clone() };
        Ok(Some(match (t, name) {
            ("int" | "bool", "real" | "numerator") => int(v),
            ("int" | "bool", "imag") => Value::from(0),
            ("int" | "bool", "denominator") => Value::from(1),
            ("float", "real") => v.clone(),
            ("float", "imag") => Value::from(0.0),
            // Any other attribute is a bound method.
            _ => Value::from_object(Method { owner: t, name: name.to_string() }),
        }))
    }

    /// A Python bound method such as `str.count`, found by a lookup. It has
    /// no public attributes, is true in a test, and raises in arithmetic and
    /// most filters. Printed, the oracle shows its memory address, so Marge
    /// refuses to print one (see [`super::holds_method`]).
    #[derive(Debug)]
    pub(super) struct Method {
        owner: &'static str,
        name: String,
    }

    impl std::fmt::Display for Method {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "<built-in method {} of {} object>", self.name, self.owner)
        }
    }

    impl minijinja::value::Object for Method {
        fn repr(self: &std::sync::Arc<Self>) -> minijinja::value::ObjectRepr {
            minijinja::value::ObjectRepr::Plain
        }

        fn render(self: &std::sync::Arc<Self>, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            std::fmt::Display::fmt(self, f)
        }
    }

    /// An item that is there. JSON holds no undefined values, so an
    /// undefined result means a missing key or index.
    fn get(v: &Value, k: &Value) -> Option<Value> {
        v.get_item(k).ok().filter(|x| !x.is_undefined())
    }

    fn key(v: &Value, k: &str) -> Value {
        match v.kind() {
            ValueKind::Map => v.get_item(&Value::from(k)).unwrap_or(Value::UNDEFINED),
            _ => Value::UNDEFINED,
        }
    }

    /// Jinja's `x.name`: a Python attribute first, then a key.
    pub fn attr(v: &Value, name: &str) -> Result<Value, Error> {
        defined(v)?;
        if let Some(record) = v.downcast_object_ref::<Record>() {
            return record.field(name);
        }
        Ok(match attribute(v, name)? {
            Some(a) => a,
            None => key(v, name),
        })
    }

    /// Jinja's `x[k]`: an item first, then, for text, a Python attribute.
    pub fn item(v: &Value, k: Value) -> Result<Value, Error> {
        defined(v)?;
        if let Some(name) = k.as_str() {
            if let Some(record) = v.downcast_object_ref::<Record>() {
                return record.field(name);
            }
            if v.kind() == ValueKind::Map
                && let Some(found) = get(v, &k) {
                return Ok(found);
            }
            return Ok(attribute(v, name)?.unwrap_or(Value::UNDEFINED));
        }
        let Ok(i) = i64::try_from(k.clone()) else { return Ok(Value::UNDEFINED) };
        let at = |len: usize| -> Option<usize> {
            let i = if i < 0 { i + len as i64 } else { i };
            (0..len as i64).contains(&i).then_some(i as usize)
        };
        Ok(match v.kind() {
            ValueKind::Seq => v.len().and_then(at).and_then(|i| get(v, &Value::from(i))).unwrap_or(Value::UNDEFINED),
            ValueKind::String => {
                let chars: Vec<char> = v.as_str().unwrap_or_default().chars().collect();
                at(chars.len()).map(|i| Value::from(chars[i].to_string())).unwrap_or(Value::UNDEFINED)
            }
            _ => Value::UNDEFINED,
        })
    }

    /// Python's `needle in v`: a key of a dict, an item of a list, a part
    /// of a string. An undefined value contains nothing.
    pub fn contains(v: &Value, needle: Value) -> Result<Value, Error> {
        Ok(Value::from(match v.kind() {
            ValueKind::Undefined => false,
            ValueKind::Map => match needle.kind() {
                ValueKind::String => get(v, &needle).is_some(),
                ValueKind::Seq | ValueKind::Map => return Err(fail("unhashable type")),
                // JSON's keys are text.
                _ if opaque(&needle) => return Err(fail("`in` with this kind of value is not implemented")),
                _ => false,
            },
            ValueKind::Seq => {
                for x in v.try_iter()? {
                    if equal(&x, &needle)? {
                        return Ok(Value::from(true));
                    }
                }
                false
            }
            ValueKind::String => match needle.as_str() {
                Some(part) => v.as_str().unwrap_or_default().contains(part),
                None => return Err(fail("'in <string>' requires string as left operand")),
            },
            _ => return Err(fail(format!("argument of type '{}' is not iterable", v.kind()))),
        }))
    }

    /// A value Marge knows less of than the oracle: a Python method, a
    /// state, an event or a time.
    fn opaque(v: &Value) -> bool {
        matches!(v.kind(), ValueKind::Plain)
    }

    /// Python's `a == b`.
    fn equal(a: &Value, b: &Value) -> Result<bool, Error> {
        if let (Some(x), Some(y)) = (num(a), num(b)) {
            return Ok(match (x, y) {
                (Num::Int(x), Num::Int(y)) => x == y,
                (Num::Float(x), Num::Float(y)) => x == y,
                // Python compares a whole number and a float exactly.
                (Num::Int(i), Num::Float(f)) | (Num::Float(f), Num::Int(i)) => {
                    f.is_finite() && f.fract() == 0.0 && f.abs() < 1.7e38 && f as i128 == i
                }
            });
        }
        // Beyond `i128`, or a method, a state and the like.
        let unknown = |v: &Value| opaque(v) || (v.kind() == ValueKind::Number && num(v).is_none());
        let nothing = |v: &Value| matches!(v.kind(), ValueKind::None | ValueKind::Undefined);
        if (unknown(a) && !nothing(b)) || (unknown(b) && !nothing(a)) {
            return Err(fail("comparing this kind of value is not implemented"));
        }
        Ok(match (a.kind(), b.kind()) {
            (ValueKind::None, ValueKind::None) | (ValueKind::Undefined, ValueKind::Undefined) => true,
            (ValueKind::String, ValueKind::String) => a.as_str() == b.as_str(),
            (ValueKind::Seq, ValueKind::Seq) => {
                if a.len() != b.len() || is_tuple(a) != is_tuple(b) {
                    return Ok(false);
                }
                for (x, y) in a.try_iter()?.zip(b.try_iter()?) {
                    if !equal(&x, &y)? {
                        return Ok(false);
                    }
                }
                true
            }
            (ValueKind::Map, ValueKind::Map) => {
                if a.len() != b.len() {
                    return Ok(false);
                }
                for k in a.try_iter()? {
                    match get(b, &k) {
                        Some(y) if equal(&a.get_item(&k)?, &y)? => {}
                        _ => return Ok(false),
                    }
                }
                true
            }
            _ => false,
        })
    }

    pub fn eq(a: &Value, b: Value) -> Result<Value, Error> {
        equal(a, &b).map(Value::from)
    }

    /// Python's `<`, `<=`, `>` and `>=`, for numbers and for text.
    pub fn order(a: &Value, b: Value, op: &str) -> Result<Value, Error> {
        use std::cmp::Ordering;
        defined(a)?;
        defined(&b)?;
        let ordering = match (num(a), num(&b)) {
            (Some(Num::Int(x)), Some(Num::Int(y))) => Some(x.cmp(&y)),
            (Some(x), Some(y)) => {
                let exact = |n: Num| match n {
                    Num::Int(i) if i.unsigned_abs() > 1 << 53 => Err(fail("comparing integers this large with fractions is not implemented")),
                    Num::Int(i) => Ok(i as f64),
                    Num::Float(f) => Ok(f),
                };
                exact(x)?.partial_cmp(&exact(y)?)
            }
            _ => match (a.as_str(), b.as_str()) {
                (Some(x), Some(y)) => Some(x.cmp(y)),
                _ if opaque(a) || opaque(&b) || a.kind() == b.kind() => {
                    return Err(fail(format!("`{op}` between values of this kind is not implemented")));
                }
                _ => return Err(type_error(op, a, &b)),
            },
        };
        Ok(Value::from(match op {
            "<" => ordering == Some(Ordering::Less),
            "<=" => matches!(ordering, Some(Ordering::Less | Ordering::Equal)),
            ">" => ordering == Some(Ordering::Greater),
            _ => matches!(ordering, Some(Ordering::Greater | Ordering::Equal)),
        }))
    }

    /// Jinja's `a ~ b`: both as text.
    pub fn concat(a: &Value, b: Value) -> Result<Value, Error> {
        let mut out = String::new();
        for v in [a, &b] {
            super::refuse_methods(v)?;
            super::py_str(v, &mut out, true);
        }
        sized(Value::from(out))
    }

    /// Text for the filters that make any value text first.
    fn text_of(v: &Value) -> Result<String, Error> {
        super::refuse_methods(v)?;
        let mut out = String::new();
        super::py_str(v, &mut out, true);
        Ok(out)
    }

    pub fn lower(v: &Value) -> Result<Value, Error> {
        text_of(v).map(|t| Value::from(t.to_lowercase()))
    }

    pub fn upper(v: &Value) -> Result<Value, Error> {
        text_of(v).and_then(|t| sized(Value::from(t.to_uppercase())))
    }

    pub fn trim(v: &Value) -> Result<Value, Error> {
        text_of(v).map(|t| Value::from(t.trim_matches(crate::number::py_is_space)))
    }

    /// Python's `len(v)`; Jinja gives an undefined value none.
    pub fn length(v: &Value) -> Result<Value, Error> {
        Ok(Value::from(match v.kind() {
            ValueKind::Undefined => 0,
            ValueKind::String => v.as_str().unwrap_or_default().chars().count(),
            ValueKind::Seq | ValueKind::Map => v.len().unwrap_or_default(),
            _ => return Err(fail(format!("object of type '{}' has no len()", v.kind()))),
        }))
    }

    /// Python's `list(v)`: the items of a list, the keys of a mapping, the
    /// characters of a text.
    pub fn list(v: &Value) -> Result<Value, Error> {
        Ok(match v.kind() {
            ValueKind::Undefined => Value::from(Vec::<Value>::new()),
            ValueKind::String => sized(Value::from(v.as_str().unwrap_or_default().chars().map(|c| Value::from(c.to_string())).collect::<Vec<_>>()))?,
            ValueKind::Seq | ValueKind::Map => Value::from(v.try_iter()?.collect::<Vec<_>>()),
            _ => return Err(fail(format!("'{}' object is not iterable", v.kind()))),
        })
    }

    /// The Python methods a template may call, and how many arguments each
    /// may be given.
    pub(super) const METHODS: [(&str, &[usize]); 12] = [
        ("get", &[1, 2]), ("split", &[0, 1]), ("lower", &[0]), ("upper", &[0]), ("strip", &[0]),
        ("startswith", &[1]), ("endswith", &[1]), ("replace", &[2]),
        ("weekday", &[0]), ("isoweekday", &[0]), ("strftime", &[1]), ("timestamp", &[0]),
    ];

    /// `v.name(args)`.
    pub fn call(v: &Value, name: &str, args: Rest<Value>) -> Result<Value, Error> {
        defined(v)?;
        let missing = || fail(format!("'{}' object has no method '{name}' that can be called so", v.kind()));
        let text = |i: usize| args.get(i).and_then(|a: &Value| a.as_str()).ok_or_else(missing);
        if let Some(record) = v.downcast_object_ref::<Record>() {
            let Some(Clock { at, shown }) = &record.clock else { return Err(missing()) };
            return match name {
                "weekday" => Ok(Value::from(shown.weekday().num_days_from_monday())),
                "isoweekday" => Ok(Value::from(shown.weekday().number_from_monday())),
                "timestamp" => Ok(Value::from(at.timestamp_micros() as f64 / 1e6)),
                "strftime" => strftime(shown, text(0)?).map(Value::from),
                _ => Err(missing()),
            };
        }
        match (v.kind(), name) {
            (ValueKind::Map, "get") => {
                let key = &args[0];
                if matches!(key.kind(), ValueKind::Seq | ValueKind::Map | ValueKind::Undefined) || opaque(key) {
                    return Err(missing());
                }
                Ok(get(v, key).unwrap_or_else(|| args.get(1).cloned().unwrap_or(Value::from(()))))
            }
            (ValueKind::String, _) => {
                let s = v.as_str().unwrap_or_default();
                match name {
                    "split" if args.is_empty() || args[0].is_none() => {
                        Ok(Value::from(s.split(crate::number::py_is_space).filter(|p| !p.is_empty()).map(Value::from).collect::<Vec<_>>()))
                    }
                    "split" if text(0)?.is_empty() => Err(fail("empty separator")),
                    "split" => Ok(Value::from(s.split(text(0)?).map(Value::from).collect::<Vec<_>>())),
                    "lower" => Ok(Value::from(s.to_lowercase())),
                    "upper" => sized(Value::from(s.to_uppercase())),
                    "strip" => Ok(Value::from(s.trim_matches(crate::number::py_is_space))),
                    "startswith" => Ok(Value::from(s.starts_with(text(0)?))),
                    "endswith" => Ok(Value::from(s.ends_with(text(0)?))),
                    "replace" => {
                        let (from, to) = (text(0)?, text(1)?);
                        if s.matches(from).count().saturating_mul(to.len()) > MAX_SIZE {
                            return Err(fail(format!("text or lists larger than {MAX_SIZE} are not implemented")));
                        }
                        Ok(Value::from(s.replace(from, to)))
                    }
                    _ => Err(missing()),
                }
            }
            _ => Err(missing()),
        }
    }

    /// Python's `strftime`, for the directives that say the same everywhere.
    fn strftime(shown: &NaiveDateTime, format: &str) -> Result<String, Error> {
        let mut out = String::new();
        let mut chars = format.chars();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some(d @ ('d' | 'm' | 'H' | 'M' | 'S' | 'y' | 'j' | 'p' | 'I' | 'a' | 'A' | 'b' | 'B' | '%')) => {
                    out.push_str(&shown.format(&format!("%{d}")).to_string());
                }
                Some('Y') if shown.year() >= 1000 => out.push_str(&shown.year().to_string()),
                d => return Err(fail(format!("strftime's `%{}` is not implemented", d.map(String::from).unwrap_or_default()))),
            }
        }
        Ok(out)
    }

    /// A moment, and what the home's clocks show at it.
    #[derive(Debug)]
    pub(super) struct Clock {
        pub at: DateTime<Utc>,
        pub shown: NaiveDateTime,
    }

    /// A Python object that is no JSON value, such as a state: the
    /// attributes Marge knows, by name. It knows more on the oracle, so a
    /// name not here is refused, as is printing it or comparing it.
    #[derive(Debug)]
    pub(super) struct Record {
        pub kind: &'static str,
        pub fields: Vec<(&'static str, Value)>,
        /// Printed as this, where Marge can.
        pub text: Option<String>,
        /// For a time, the moment.
        pub clock: Option<Clock>,
    }

    impl Record {
        fn field(&self, name: &str) -> Result<Value, Error> {
            match self.fields.iter().find(|(k, _)| *k == name) {
                Some((_, v)) => Ok(v.clone()),
                None => Err(fail(format!("`{name}` of a {} is not implemented", self.kind))),
            }
        }
    }

    impl minijinja::value::Object for Record {
        fn repr(self: &std::sync::Arc<Self>) -> minijinja::value::ObjectRepr {
            minijinja::value::ObjectRepr::Plain
        }

        fn render(self: &std::sync::Arc<Self>, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.text.as_deref().unwrap_or(self.kind))
        }
    }

    /// A Python tuple: a list that prints with round brackets and is equal
    /// to no list.
    #[derive(Debug)]
    pub(super) struct Tuple(pub Vec<Value>);

    impl minijinja::value::Object for Tuple {
        fn repr(self: &std::sync::Arc<Self>) -> minijinja::value::ObjectRepr {
            minijinja::value::ObjectRepr::Seq
        }

        fn get_value(self: &std::sync::Arc<Self>, key: &Value) -> Option<Value> {
            self.0.get(usize::try_from(key.clone()).ok()?).cloned()
        }

        fn enumerate(self: &std::sync::Arc<Self>) -> minijinja::value::Enumerator {
            minijinja::value::Enumerator::Seq(self.0.len())
        }
    }

    pub(super) fn is_tuple(v: &Value) -> bool {
        v.downcast_object_ref::<Tuple>().is_some()
    }

    /// Jinja's `default(d, boolean)`.
    /// Arguments are taken as given: an explicit `none` is a default.
    pub fn default(v: &Value, args: Rest<Value>) -> Value {
        let boolean = args.get(1).is_some_and(Value::is_true);
        if v.is_undefined() || (boolean && !v.is_true()) {
            args.first().cloned().unwrap_or_else(|| Value::from(""))
        } else {
            v.clone()
        }
    }

    /// Jinja's `string`: Python's `str()`.
    pub fn string(v: &Value) -> Result<Value, Error> {
        super::refuse_methods(v)?;
        let mut out = String::new();
        super::py_str(v, &mut out, true);
        Ok(Value::from(out))
    }

    /// Jinja's `truncate(length, killwords, end, leeway)`, lengths in code
    /// points; leeway defaults to Jinja's policy of 5.
    pub fn truncate(v: &Value, length: Option<i64>, killwords: Option<bool>, end: Option<String>, leeway: Option<i64>) -> Result<Value, Error> {
        let (length, end, leeway) = (length.unwrap_or(255), end.unwrap_or_else(|| "...".into()), leeway.unwrap_or(5));
        let len = match v.kind() {
            ValueKind::Undefined => 0,
            ValueKind::String => v.as_str().unwrap_or_default().chars().count(),
            ValueKind::Seq | ValueKind::Map => v.len().unwrap_or(0),
            _ => return Err(fail(format!("truncate of '{v}' is not implemented"))),
        };
        // Python's integers do not overflow; these sums cannot in i128.
        if len as i128 <= i128::from(length) + i128::from(leeway) {
            return Ok(v.clone());
        }
        let Some(s) = v.as_str() else { return Err(fail(format!("truncate of '{v}' is not implemented"))) };
        let keep = usize::try_from(i128::from(length) - end.chars().count() as i128).unwrap_or(0);
        let head: String = s.chars().take(keep).collect();
        let head = if killwords.unwrap_or(false) { head.as_str() } else { head.rsplit_once(' ').map_or(head.as_str(), |(a, _)| a) };
        Ok(Value::from(format!("{head}{end}")))
    }

    use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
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
        // `vet` admits only whole precisions from 0 up.
        let precision = args.first().and_then(|p| u64::try_from(p.clone()).ok()).unwrap_or(0);
        let method = args.get(1).and_then(|m| m.as_str().map(str::to_string)).unwrap_or_else(|| "common".into());
        // The oracle starts with `float(10**precision)`, which overflows
        // from 309 on whatever the method; below that it is exact.
        let multiplier = format!("1e{precision}").parse::<f64>().ok().filter(|m| m.is_finite());
        let rounded = float_of(v).zip(multiplier).and_then(|(f, m)| {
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

    /// A Python number: bool and int are exact integers, float is a float.
    #[derive(Clone, Copy)]
    enum Num {
        Int(i128),
        Float(f64),
    }

    fn num(v: &Value) -> Option<Num> {
        match v.kind() {
            ValueKind::Bool => Some(Num::Int(i128::from(v.is_true()))),
            ValueKind::Number if v.is_integer() => i128::try_from(v.clone()).ok().map(Num::Int),
            ValueKind::Number => f64::try_from(v.clone()).ok().map(Num::Float),
            _ => None,
        }
    }

    /// Python applies `int_op` to two ints (exactly: Marge refuses results
    /// beyond `i128`) and `float_op` once either side is a float.
    fn arith(a: Num, b: Num, int_op: fn(i128, i128) -> Option<i128>, float_op: fn(f64, f64) -> f64) -> Result<Value, Error> {
        match (a, b) {
            (Num::Int(x), Num::Int(y)) => int_op(x, y).map(Value::from).ok_or_else(|| fail("integers this large are not implemented")),
            (x, y) => {
                let f = |n: Num| match n {
                    Num::Int(i) => i as f64,
                    Num::Float(f) => f,
                };
                Ok(Value::from(float_op(f(x), f(y))))
            }
        }
    }

    /// The largest text or list `+` and `*` may build, counting nested
    /// lists in full. Python would try any size and fail when memory runs
    /// out; Marge refuses rather than abort or spend minutes printing.
    const MAX_SIZE: usize = 1 << 20;

    /// The size of a value as printing it would see it: characters of text,
    /// one per other item, with nested lists counted in full. Counting
    /// stops past `MAX_SIZE`, so this is cheap even for shared structure.
    fn size(v: &Value, budget: usize) -> usize {
        match v.kind() {
            ValueKind::String => v.as_str().map_or(0, |s| s.len()),
            ValueKind::Seq | ValueKind::Map => {
                let mut total = 1;
                if let Ok(items) = v.try_iter() {
                    for i in items {
                        let item = if v.kind() == ValueKind::Map { v.get_item(&i).unwrap_or_default() } else { i };
                        total += size(&item, budget.saturating_sub(total)) + 1;
                        if total > budget {
                            break;
                        }
                    }
                }
                total
            }
            _ => 1,
        }
    }

    fn sized(v: Value) -> Result<Value, Error> {
        if size(&v, MAX_SIZE) > MAX_SIZE {
            return Err(fail(format!("text or lists larger than {MAX_SIZE} are not implemented")));
        }
        Ok(v)
    }

    /// Python's `seq * n` for text or a list: empty for n <= 0.
    fn repeat(seq: &Value, n: Num) -> Result<Value, Error> {
        let Num::Int(n) = n else {
            return Err(fail("can't multiply sequence by non-int of type 'float'"));
        };
        // Python takes n <= 0 as 0, and raises past an index-sized integer.
        let n = match usize::try_from(n.max(0)) {
            Ok(n) if i64::try_from(n).is_ok() => n,
            _ => return Err(fail("cannot fit 'int' into an index-sized integer")),
        };
        if size(seq, MAX_SIZE).max(1).saturating_mul(n) > MAX_SIZE {
            return Err(fail(format!("text or lists larger than {MAX_SIZE} are not implemented")));
        }
        Ok(match seq.as_str() {
            Some(s) => Value::from(s.repeat(n)),
            None => {
                let items: Vec<Value> = seq.try_iter()?.collect();
                Value::from((0..n).flat_map(|_| items.iter().cloned()).collect::<Vec<_>>())
            }
        })
    }

    fn type_error(op: &str, a: &Value, b: &Value) -> Error {
        fail(format!("unsupported operand types for {op}: '{}' and '{}'", a.kind(), b.kind()))
    }

    /// Python's `a + b`: numbers add, text and lists concatenate.
    pub fn add(a: &Value, b: Value) -> Result<Value, Error> {
        defined(a)?;
        defined(&b)?;
        if let (Some(x), Some(y)) = (num(a), num(&b)) {
            return arith(x, y, i128::checked_add, |x, y| x + y);
        }
        match (a.kind(), b.kind()) {
            (ValueKind::String, ValueKind::String) => {
                sized(Value::from(format!("{}{}", a.as_str().unwrap_or_default(), b.as_str().unwrap_or_default())))
            }
            (ValueKind::Seq, ValueKind::Seq) => sized(Value::from(a.try_iter()?.chain(b.try_iter()?).collect::<Vec<_>>())),
            _ => Err(type_error("+", a, &b)),
        }
    }

    /// Python's `a - b`, for numbers only.
    pub fn sub(a: &Value, b: Value) -> Result<Value, Error> {
        defined(a)?;
        defined(&b)?;
        match (num(a), num(&b)) {
            (Some(x), Some(y)) => arith(x, y, i128::checked_sub, |x, y| x - y),
            _ => Err(type_error("-", a, &b)),
        }
    }

    /// Python's `a * b`: numbers multiply; text or a list times an int
    /// repeats.
    pub fn mul(a: &Value, b: Value) -> Result<Value, Error> {
        defined(a)?;
        defined(&b)?;
        let seq = |v: &Value| matches!(v.kind(), ValueKind::String | ValueKind::Seq);
        match (num(a), num(&b)) {
            (Some(x), Some(y)) => arith(x, y, i128::checked_mul, |x, y| x * y),
            (None, Some(n)) if seq(a) => repeat(a, n),
            (Some(n), None) if seq(&b) => repeat(&b, n),
            _ => Err(type_error("*", a, &b)),
        }
    }

    /// Jinja's `join`: each item as Python's `str()` writes it.
    pub fn join(v: &Value, sep: Option<Value>) -> Result<Value, Error> {
        let str_of = |v: &Value| {
            let mut s = String::new();
            super::py_str(v, &mut s, true);
            s
        };
        super::refuse_methods(v)?;
        if let Some(sep) = &sep {
            super::refuse_methods(sep)?;
        }
        let sep = sep.as_ref().map(str_of).unwrap_or_default();
        // The result is the items plus a separator between each pair: count
        // it before building it, since a separator multiplies the length.
        let too_big = || fail(format!("text or lists larger than {MAX_SIZE} are not implemented"));
        let within = |items: usize, bytes: usize| items.saturating_sub(1).saturating_mul(sep.len()).saturating_add(bytes) <= MAX_SIZE;
        let mut out = String::new();
        match v.kind() {
            ValueKind::Undefined => {}
            ValueKind::String => {
                let text = v.as_str().unwrap_or_default();
                if !within(text.chars().count(), text.len()) {
                    return Err(too_big());
                }
                for (n, ch) in text.chars().enumerate() {
                    if n > 0 {
                        out.push_str(&sep);
                    }
                    out.push(ch);
                }
            }
            ValueKind::Seq | ValueKind::Map | ValueKind::Iterable => {
                for (n, item) in v.try_iter()?.enumerate() {
                    if n > 0 {
                        out.push_str(&sep);
                    }
                    out.push_str(&str_of(&item));
                    if out.len() > MAX_SIZE {
                        return Err(too_big());
                    }
                }
            }
            _ => return Err(fail(format!("can only join an iterable, not '{v}'"))),
        }
        Ok(Value::from(out))
    }

    /// Jinja's `tojson`: Python's `json.dumps(v, sort_keys=True)`, with
    /// `<`, `>`, `&` and `'` escaped. Raises on an undefined value.
    pub fn tojson(v: &Value) -> Result<Value, Error> {
        defined(v)?;
        let mut out = String::new();
        dumps(v, &mut out)?;
        let out = out.replace('<', "\\u003c").replace('>', "\\u003e").replace('&', "\\u0026").replace('\'', "\\u0027");
        // Escaping can make the text six times its input, and a chain of
        // `tojson` compounds that.
        if out.len() > MAX_SIZE {
            return Err(fail(format!("text or lists larger than {MAX_SIZE} are not implemented")));
        }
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
    /// Guard `{% for %}` iterables so `none` raises `TypeError` like Python Jinja2
    /// while `Undefined` still iterates zero times.
    pub fn iter(v: &Value) -> Result<Value, Error> {
        if v.kind() == ValueKind::None {
            return Err(fail("'NoneType' object is not iterable"));
        }
        Ok(v.clone())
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
        env.add_filter("py_add", py::add);
        env.add_filter("py_sub", py::sub);
        env.add_filter("py_mul", py::mul);
        env.add_filter("py_div", py::div);
        env.add_filter("py_attr", py::attr);
        env.add_filter("py_item", py::item);
        env.add_filter("py_in", py::contains);
        env.add_filter("py_same", |v: Value| v);
        env.add_filter("py_eq", py::eq);
        env.add_filter("py_order", py::order);
        env.add_filter("py_concat", py::concat);
        env.add_filter("py_call", py::call);
        env.add_filter("py_iter", py::iter);
        env.add_filter("lower", py::lower);
        env.add_filter("upper", py::upper);
        env.add_filter("trim", py::trim);
        env.add_filter("length", py::length);
        env.add_filter("count", py::length);
        env.add_filter("list", py::list);
        env.add_filter("default", py::default);
        env.add_filter("string", py::string);
        env.add_filter("truncate", py::truncate);
        env.set_fuel(Some(MAX_TEMPLATE_FUEL));
        env.set_formatter(|out, _state, value| {
            refuse_methods(value)?;
            let mut text = String::new();
            py_str(value, &mut text, true);
            out.write_str(&text).map_err(minijinja::Error::from)
        });
        Templates { env }
    }
}

/// Whether a value is or holds a Python bound method.
fn holds_method(v: &Value) -> bool {
    match v.kind() {
        ValueKind::Seq | ValueKind::Map => v.try_iter().is_ok_and(|mut items| {
            items.any(|i| holds_method(&i) || (v.kind() == ValueKind::Map && v.get_item(&i).is_ok_and(|x| holds_method(&x))))
        }),
        _ => match v.downcast_object_ref::<py::Record>() {
            Some(record) => record.text.is_none(),
            None => v.downcast_object_ref::<py::Method>().is_some(),
        },
    }
}

fn holds_record(v: &Value) -> bool {
    match v.kind() {
        ValueKind::Seq | ValueKind::Map => v.try_iter().is_ok_and(|mut items| {
            items.any(|i| holds_record(&i) || (v.kind() == ValueKind::Map && v.get_item(&i).is_ok_and(|x| holds_record(&x))))
        }),
        _ => v.downcast_object_ref::<py::Record>().is_some(),
    }
}

/// The oracle prints a bound method with its memory address, which Marge
/// cannot reproduce, so printing one is refused.
fn refuse_methods(v: &Value) -> Result<(), minijinja::Error> {
    // What prints by itself may print otherwise inside a list.
    let inside = |v: &Value| matches!(v.kind(), ValueKind::Seq | ValueKind::Map) && holds_record(v);
    if holds_method(v) || inside(v) {
        return Err(minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, "printing this Python object is not implemented"));
    }
    Ok(())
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
        ValueKind::Undefined if top => {}
        ValueKind::Undefined => out.push_str("Undefined"),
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
            let tuple = py::is_tuple(v);
            out.push(if tuple { '(' } else { '[' });
            if let Ok(items) = v.try_iter() {
                for (i, item) in items.enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    py_str(&item, out, false);
                }
            }
            if tuple && v.len() == Some(1) {
                out.push(',');
            }
            out.push(if tuple { ')' } else { ']' });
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

/// The most a template may print: twice the largest MQTT payload Marge
/// takes, so any template that prints its payload whole has room. Each
/// operation is bounded on its own, but a template may repeat one:
/// `{{value}}` 455 times over a 1 MiB payload printed 455 MiB, and held a
/// gigabyte and more on the way. The oracle has no bound; past this one
/// Marge refuses the render, as it does an oversized operation.
pub const MAX_OUTPUT: usize = 2 << 20;

/// Where a render prints: refuses past [`MAX_OUTPUT`].
struct Capped(Vec<u8>);

impl std::io::Write for Capped {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + buf.len() > MAX_OUTPUT {
            return Err(std::io::Error::other("too long"));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn render_capped(tmpl: &minijinja::Template<'_, '_>, ctx: Value) -> Result<String, String> {
    let mut out = Capped(Vec::new());
    match tmpl.render_captured_to(ctx, &mut out) {
        Ok(_) => String::from_utf8(out.0).map_err(|e| e.to_string()),
        Err(e) if e.kind() == minijinja::ErrorKind::WriteFailure => {
            Err(format!("the template prints more than {} MiB", MAX_OUTPUT >> 20))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// The longest result of an automation's template the oracle takes.
const MAX_RESULT: usize = 256 * 1024;

impl Templates {
    /// Templates that may read the home, for automations.
    pub fn for_automations() -> Self {
        let mut templates = Self::default();
        home::register(&mut templates.env);
        templates
    }

    /// Render an automation's template, compiling it the first time. The
    /// result is stripped of surrounding whitespace.
    pub fn render_in_automation(&mut self, source: &str, home: Arc<dyn Home>, trigger: Value) -> Result<String, String> {
        let empty = serde_json::Map::new();
        self.render_in_automation_with(source, home, trigger, &empty, &empty, None)
    }

    /// Render an automation's template with `trigger`, run `vars`, a staged
    /// `overlay` (for in-progress `variables:` steps without cloning `vars`),
    /// and an optional block-local `repeat` variable.
    pub fn render_in_automation_with(
        &mut self,
        source: &str,
        home: Arc<dyn Home>,
        trigger: Value,
        vars: &serde_json::Map<String, serde_json::Value>,
        overlay: &serde_json::Map<String, serde_json::Value>,
        repeat: Option<&Value>,
    ) -> Result<String, String> {
        if self.env.get_template(source).is_err() {
            let compiled = translate(source, Scope { variables: None, refused: &[], home: true })?;
            self.env.add_template_owned(source.to_string(), compiled).map_err(|e| e.to_string())?;
        }
        let tmpl = self.env.get_template(source).map_err(|e| e.to_string())?;
        let mut ctx_map: std::collections::BTreeMap<&str, Value> = std::collections::BTreeMap::new();
        ctx_map.insert("trigger", trigger);
        for (k, v) in vars {
            ctx_map.insert(k.as_str(), Value::from_serialize(v));
        }
        for (k, v) in overlay {
            ctx_map.insert(k.as_str(), Value::from_serialize(v));
        }
        if let Some(rep) = repeat {
            ctx_map.insert("repeat", rep.clone());
        }
        ctx_map.insert(home::HOME, Value::from_object(home::Reader(home)));
        let ctx = Value::from_iter(ctx_map);
        let out = render_capped(&tmpl, ctx)?;
        if out.chars().count() > MAX_RESULT {
            return Err(format!("the template prints more than {MAX_RESULT} characters"));
        }
        Ok(out.trim_matches(crate::number::py_is_space).to_string())
    }

    /// Render a `numeric_state` `value_template` with `state` (the entity's
    /// state object) and any active run/trigger variables.
    pub fn render_state_template(
        &mut self,
        source: &str,
        home: Arc<dyn Home>,
        entity_state: &crate::State,
        trigger: Option<&Value>,
        vars: &serde_json::Map<String, serde_json::Value>,
        repeat: Option<&Value>,
    ) -> Result<String, String> {
        if self.env.get_template(source).is_err() {
            let compiled = translate(source, Scope { variables: None, refused: &[], home: true })?;
            self.env.add_template_owned(source.to_string(), compiled).map_err(|e| e.to_string())?;
        }
        let tmpl = self.env.get_template(source).map_err(|e| e.to_string())?;
        let mut ctx_map: std::collections::BTreeMap<&str, Value> = std::collections::BTreeMap::new();
        if let Some(t) = trigger {
            ctx_map.insert("trigger", t.clone());
        }
        for (k, v) in vars {
            ctx_map.insert(k.as_str(), Value::from_serialize(v));
        }
        if let Some(rep) = repeat {
            ctx_map.insert("repeat", rep.clone());
        }
        ctx_map.insert("state", home::state_value(entity_state));
        ctx_map.insert(home::HOME, Value::from_object(home::Reader(home)));
        let ctx = Value::from_iter(ctx_map);
        let out = render_capped(&tmpl, ctx)?;
        if out.chars().count() > MAX_RESULT {
            return Err(format!("the template prints more than {MAX_RESULT} characters"));
        }
        Ok(out.trim_matches(crate::number::py_is_space).to_string())
    }

    /// Compile `source` under `key`, replacing any previous template.
    pub fn set(&mut self, key: &str, source: &str) -> Result<(), String> {
        let source = translate(source, Scope { variables: None, refused: &[], home: false })?;
        self.env.add_template_owned(key.to_string(), source).map_err(|e| e.to_string())
    }

    /// Whether `source` compiles, without keeping it.
    pub fn check(&self, source: &str) -> Result<(), String> {
        let source = translate(source, Scope { variables: None, refused: &[], home: false })?;
        self.env.template_from_str(&source).map(|_| ()).map_err(|e| e.to_string())
    }

    /// Render a command template: `value` is what would be sent without
    /// the template, and `vars` the call's other variables, such as the
    /// entity id or a colour's channels. The result is stripped of
    /// surrounding whitespace.
    /// Render a command template. `value` is a template value, not JSON, so
    /// an integer beyond 64 bits reaches the template whole, as on the oracle.
    pub fn render_command(&self, key: &str, value: Value, vars: serde_json::Map<String, serde_json::Value>) -> Result<String, String> {
        let tmpl = self.env.get_template(key).map_err(|e| e.to_string())?;
        let ctx = context! { value => value, ..Value::from_serialize(&vars) };
        let out = render_capped(&tmpl, ctx)?;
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
        self.render_value_with(key, payload, serde_json::Map::new())
    }

    /// [`render_value`](Self::render_value) with additional template variables
    /// (such as cover `config_attributes`: `position_open`, `position_closed`,
    /// `tilt_min`, `tilt_max`).
    pub fn render_value_with(
        &self,
        key: &str,
        payload: &str,
        mut extra: serde_json::Map<String, serde_json::Value>,
    ) -> Result<String, String> {
        let tmpl = self.env.get_template(key).map_err(|e| e.to_string())?;
        extra.insert("value".into(), serde_json::Value::String(payload.to_string()));
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(payload) {
            extra.insert("value_json".into(), json);
        }
        let ctx = Value::from_serialize(&extra);
        let out = render_capped(&tmpl, ctx)?;
        let trimmed = out.trim_matches(crate::number::py_is_space);
        Ok(if trimmed.len() == out.len() { out } else { trimmed.to_string() })
    }
}

#[cfg(test)]
#[path = "template/tests.rs"]
mod automation_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn render(src: &str, payload: &str) -> Result<String, String> {
        let mut t = Templates::default();
        t.set("k", src)?;
        t.render_value("k", payload)
    }

    /// The review of 2026-12-21 printed 455 MiB from this, and held 1.4 GB.
    #[test]
    fn a_template_prints_at_most_max_output() {
        let src = "{{value}}".repeat(455);
        assert!(src.len() <= MAX_TEMPLATE_LEN);
        let big = "x".repeat(1 << 20);
        let refused = render(&src, &big);
        assert!(refused.as_ref().is_err_and(|e| e.contains("prints more than 2 MiB")), "{:?}", refused.map(|o| o.len()));
        assert_eq!(render("{{value}}{{value}}", &big).map(|o| o.len()), Ok(2 << 20), "a payload twice fits");
        assert_eq!(render(&src, "ab").map(|o| o.len()), Ok(910));
        let mut t = Templates::default();
        t.set("c", &src).unwrap();
        let refused = t.render_command("c", Value::from(big.as_str()), serde_json::Map::new());
        assert!(refused.is_err_and(|e| e.contains("prints more than")));
    }

    /// The review of 2026-12-18 reproduced an abort from six chained
    /// `join`s on a 1,000-character message (2.3 GB asked for), and from
    /// `tojson` compounding. Each is now refused at render.
    #[test]
    fn growing_filters_are_held_to_the_size_bound() {
        let joins = format!("{{{{ value{} }}}}", " | join('aaaaaaaaaaaaaaaaaaaa')".repeat(6));
        let err = render(&joins, &"x".repeat(1000)).unwrap_err();
        assert!(err.contains("larger than"), "{err}");
        let tojsons = format!("{{{{ value{} }}}}", " | tojson".repeat(12));
        let err = render(&tojsons, &"<".repeat(1000)).unwrap_err();
        assert!(err.contains("larger than"), "{err}");
        // One step under the bound still renders.
        assert_eq!(render("{{ value | join('-') }}", "abc").unwrap(), "a-b-c");
        assert_eq!(render("{{ value_json | join(', ') }}", "[1, 2]").unwrap(), "1, 2");
    }

    /// Every way to nest, at the longest template accepted, parses, is
    /// refused or translated, and is dropped on a 2 MiB stack (a tokio
    /// worker's), in a debug build. The review reproduced a stack overflow
    /// from `value_json` and 3,000 `.a`.
    #[test]
    fn deep_templates_are_refused_without_overflowing() {
        let fill = |unit: &str, open: &str, close: &str| {
            let n = (MAX_TEMPLATE_LEN - 16) / (unit.len() + close.len()).max(1);
            format!("{{{{ {}{open}{}{} }}}}", unit.repeat(n), "x", close.repeat(n))
        };
        let shapes = vec![
            format!("{{{{ value_json{} }}}}", ".a".repeat((MAX_TEMPLATE_LEN - 20) / 2)),
            format!("{{{{ value_json{} }}}}", "[0]".repeat((MAX_TEMPLATE_LEN - 20) / 3)),
            format!("{{{{ value{} }}}}", "|int".repeat((MAX_TEMPLATE_LEN - 20) / 4)),
            format!("{{{{ value{} }}}}", "+1".repeat((MAX_TEMPLATE_LEN - 20) / 2)),
            format!("{{{{ 1{} }}}}", " if 1 else 1".repeat((MAX_TEMPLATE_LEN - 20) / 12)),
            format!("{{{{ value{} }}}}", " ~ 1".repeat((MAX_TEMPLATE_LEN - 20) / 4)),
            format!("{{{{ value{} }}}}", " and 1".repeat((MAX_TEMPLATE_LEN - 20) / 6)),
            format!("{{{{ value{} }}}}", " == 1".repeat((MAX_TEMPLATE_LEN - 20) / 5)),
            format!("{{{{ value{} }}}}", " in 1".repeat((MAX_TEMPLATE_LEN - 20) / 5)),
            format!("{{{{ value{} }}}}", " is none".repeat((MAX_TEMPLATE_LEN - 20) / 8)),
            format!("{{{{ value{} }}}}", ".lower()".repeat((MAX_TEMPLATE_LEN - 20) / 8)),
            fill("[", "", "]"),
            fill("value.get(", "", ")"),
            format!("{{{{ {}x{} }}}}", "value.get(".repeat(32), ")".repeat(32)),
            format!("{{{{ {}1{} }}}}", "[".repeat(31), "]".repeat(31)),
            fill("(", "", ")"),
            fill("-", "", ""),
            fill("not ", "", ""),
            format!("{{{{ {}x{} }}}}", "(- - - - - - - - ".repeat(149), ")".repeat(149)),
            format!("{{{{ {}x{} }}}}", "(not not not not not not not not ".repeat(110), ")".repeat(110)),
            "{% if 1 %}".repeat((MAX_TEMPLATE_LEN - 10) / 21) + &"{% endif %}".repeat((MAX_TEMPLATE_LEN - 10) / 21),
        ];
        let handle = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || {
                for src in shapes {
                    // Each shape is within the bound, so it reaches the parser.
                    assert!(src.len() <= MAX_TEMPLATE_LEN, "{}", src.len());
                    let refused = vet(&src, &["value", "value_json"]).is_err();
                    let mut t = Templates::default();
                    assert!(refused == t.set("k", &src).is_err(), "{}", &src[..40]);
                    if !refused {
                        let _ = t.render_value("k", "1");
                    }
                }
            })
            .unwrap();
        handle.join().expect("no stack overflow");
        let reproduced = format!("{{{{ value_json{} }}}}", ".a".repeat(3000));
        assert!(vet(&reproduced, &["value_json"]).unwrap_err().contains("longer than"));
        let long = format!("{{{{ value{} }}}}", " ".repeat(MAX_TEMPLATE_LEN));
        assert!(vet(&long, &["value"]).unwrap_err().contains("longer than"));
        let deep = format!("{{{{ value_json{} }}}}", ".a".repeat(100));
        assert!(vet(&deep, &["value_json"]).unwrap_err().contains("deeper than"));
        // The bound is Marge's, below MiniJinja's parser's own (at 38).
        assert!(vet(&format!("{{{{ value_json{} }}}}", ".a".repeat(31)), &["value_json"]).is_ok());
        let deepest = format!("{{{{ value_json{} }}}}", ".a".repeat(32));
        assert!(vet(&deepest, &["value_json"]).unwrap_err().contains("deeper than 32"));
        let sums = format!("{{{{ 1{} }}}}", " + 1".repeat(32));
        assert!(vet(&sums, &["value"]).unwrap_err().contains("deeper than 32"));
    }

    /// How many hand-written vectors `vet` admits, and how many of those
    /// Marge refuses at render where the oracle renders.
    const VALUE_CHECKED: usize = 20_907;
    const VALUE_REFUSED: usize = 3;

    /// Every vector whose template `vet` accepts renders as on the oracle;
    /// an error on one side is an error on the other.
    #[test]
    fn templates_render_as_on_the_oracle() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../tests/data/template_vectors.json")).unwrap();
        assert_eq!(v["home_assistant"], crate::HA_VERSION, "vectors are from another release; regenerate them");
        let (mut checked, mut refused, mut wrong) = (0, 0, Vec::new());
        for row in v["value"].as_array().unwrap() {
            let (src, payload, want) = (row[0].as_str().unwrap(), row[1].as_str().unwrap(), row[2].as_str());
            if vet(src, &["value", "value_json"]).is_err() {
                continue;
            }
            checked += 1;
            let got = match render(src, payload) {
                // Refused at render, where the oracle renders: counted below.
                Err(e) if e.contains("not implemented") && want.is_some_and(|w| w != "PYTHON_OBJECT") => {
                    refused += 1;
                    continue;
                }
                got => got.ok(),
            };
            // The oracle printed a Python object; Marge must refuse.
            let want = want.filter(|w| *w != "PYTHON_OBJECT");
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
            let got = t.render_command("k", Value::from_serialize(value), vars.as_object().unwrap().clone()).ok();
            if got.as_deref() != want {
                wrong.push(format!("{src} with {value}: oracle {want:?}, Marge {got:?}"));
            }
        }
        assert!(wrong.is_empty(), "{} of {checked} differ:\n{}", wrong.len(), wrong.join("\n"));
        // Only dividing integers that floats cannot hold is refused.
        assert_eq!((checked, refused), (VALUE_CHECKED, VALUE_REFUSED), "vectors checked and refused");
        let attributes: Vec<(String, Vec<String>)> = py::ATTRIBUTES.iter()
            .map(|(t, a)| (t.to_string(), a.iter().map(|s| s.to_string()).collect())).collect();
        let oracle: Vec<(String, Vec<String>)> = v["python_attributes"].as_object().unwrap().iter()
            .map(|(t, a)| (t.clone(), serde_json::from_value(a.clone()).unwrap())).collect();
        assert_eq!(attributes, oracle, "Python's attributes differ from the oracle's");
    }

    /// Templates generated from `vet`'s grammar (`template_vectors.py`),
    /// rendered on the oracle. Each one `vet` accepts must render as there,
    /// or fail as there, or be refused at render with a message that says
    /// so. The counts are pinned: they may change only with the vectors or
    /// with what Marge implements, never silently.
    #[test]
    fn generated_templates_render_as_on_the_oracle() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../tests/data/template_vectors.json")).unwrap();
        let (mut checked, mut refused, mut wrong) = (0, Vec::new(), Vec::new());
        let mut compare = |src: &str, input: String, got: Result<String, String>, want: Option<&str>| {
            checked += 1;
            let want = want.filter(|w| *w != "PYTHON_OBJECT");
            match got {
                Err(e) if e.contains("not implemented") && want.is_some() => refused.push(format!("{src} with {input}: {e}")),
                got if got.as_deref().ok() == want => {}
                got => wrong.push(format!("{src} with {input}: oracle {want:?}, Marge {got:?}")),
            }
        };
        for row in v["generated_value"].as_array().unwrap() {
            let (src, payload, want) = (row[0].as_str().unwrap(), row[1].as_str().unwrap(), row[2].as_str());
            if vet(src, &["value", "value_json"]).is_ok() {
                compare(src, format!("{payload:?}"), render(src, payload), want);
            }
        }
        for row in v["generated_command"].as_array().unwrap() {
            let (src, value, want) = (row[0].as_str().unwrap(), &row[1], row[3].as_str());
            if vet(src, &["value"]).is_ok() {
                let mut t = Templates::default();
                t.set("k", src).unwrap();
                compare(src, value.to_string(), t.render_command("k", Value::from_serialize(value), serde_json::Map::new()), want);
            }
        }
        let sample = |v: &[String]| v.iter().take(400).cloned().collect::<Vec<_>>().join("\n");
        assert!(wrong.is_empty(), "{} of {checked} differ:\n{}", wrong.len(), sample(&wrong));
        assert_eq!((checked, refused.len()), (GENERATED_CHECKED, GENERATED_REFUSED), "refused:\n{}", sample(&refused));
    }

    /// How many generated vectors `vet` admits, and how many of those Marge
    /// refuses at render where the oracle renders.
    /// The refusals are integers beyond `i128` and exact division of
    /// integers that floats cannot hold, both of which Python handles.
    const GENERATED_CHECKED: usize = 39_300;
    const GENERATED_REFUSED: usize = 44;

    #[test]
    fn json_fields() {
        assert_eq!(render("{{ value_json.temperature }}", r#"{"temperature": 18.4}"#).unwrap(), "18.4");
        assert_eq!(render("{{ value_json.missing }}", r#"{"temperature": 18.4}"#).unwrap(), "");
        assert!(render("{{ value_json.temperature }}", "garbage").is_err());
    }

    /// Raw text that ends in `{` must not join the tag after it once the
    /// template is written out again (whitespace control can bring them
    /// together). Each expectation was rendered on the oracle.
    #[test]
    fn raw_text_does_not_join_the_next_tag() {
        assert_eq!(render("{ {{- value }}", "1").as_deref(), Ok("{1"));
        assert_eq!(render("a{ {%- if value %}b{% endif %}", "1").as_deref(), Ok("a{b"));
        assert_eq!(render("{ {{- value }} }", "1").as_deref(), Ok("{1 }"));
    }

    /// `+` and `*` refuse to build text or lists past a size, counting
    /// nested lists in full, where Python would run out of memory.
    #[test]
    fn repetition_is_bounded() {
        let refused = |r: Result<String, String>| r.is_err_and(|e| e.contains("not implemented"));
        assert!(refused(render("{{ value * 2000000 }}", "ab")));
        assert_eq!(render("{{ (value * 300000) | length }}", "ab").as_deref(), Ok("600000"));
        let nested = r#"{"a": [[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]]}"#;
        assert!(refused(render("{{ value_json.a * 200000 }}", nested)));
        assert!(render("{{ (value_json.a * 2) }}", nested).is_ok());
        assert!(refused(render("{{ ((value * 600000) + (value * 600000)) }}", "a")));
        assert_eq!(render("{{ value * (0 - 3) }}{{ value * 0 }}|", "ab").as_deref(), Ok("|"));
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
                   "{{ value | round(2, 'floor', -1) }}", "{{ value | int(0, 16) }}", "{{ value | round }}",
                   r#"{% if "battery" in value_json %}{{ value_json["battery"] }}{% endif %}"#,
                   "{% if value %}a{% elif value_json.b %}b{% else %}c{% endif %}", "{{ value_json[-1] }}",
                   "{% set x = value | int %}{{ x }}",
                   "{% for x in value_json %}{{ loop.index }}:{{ x }}{% else %}empty{% endfor %}",
                   "{{ value_json.a | default('', true) | string | truncate(254, true, '', 0) }}"] {
            assert!(vet(ok, vars).is_ok(), "{ok}: {:?}", vet(ok, vars));
        }
        for (bad, why) in [
            ("{{ value | regex_replace('a', 'b') }}", "regex_replace"), ("{{ this.state }}", "this"),
            ("{{ entity_id }}", "entity_id"), ("{{ states('sensor.x') }}", "calls"), ("{{ states.sensor.x.state }}", "states"),
            ("{{ now() }}", "calls"), ("{{ value.encode() }}", "encode"), ("{{ value.split(',', 1) }}", "split"), ("{{ value_json[value] }}", "[]"),
            ("{% set x %}hi{% endset %}", "statements"), ("{% macro f() %}{% endmacro %}", "statements"),
            ("{% for a, b in value_json %}{{ a }}{% endfor %}", "single variable"),
            ("{% for x in value_json if x %}{{ x }}{% endfor %}", "filtered"),
            ("{% for x in value_json recursive %}{{ x }}{% endfor %}", "recursive"),
            ("{{ loop.index }}", "loop"),
            ("{% for x in value_json %}{{ loop.cycle('a', 'b') }}{% endfor %}", "cycle"),
            ("{{ value_json._private }}", "_private"), ("{{ value_json['_x'] }}", "[]"),
            ("{{ 1 < value < 3 }}", "chain"), ("{{ value is defined is none }}", "test of a test"), ("{{ value is number }}", "number"),
            ("{{ value | truncate(2) }}", "ending"), ("{{ value | truncate(-1) }}", "length"),
            ("{{ value | truncate(5, 1) }}", "true or false"), ("{{ value | default(1, 'x') }}", "true or false"),
            ("{{ value | truncate(5, true, 0) }}", "ending"), ("{{ value | abs }}", "abs"),
            ("{{ value % 2 }}", "operator"), ("{{ value | round(-1) }}", "precision"), ("{{ value ", ""),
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

    #[test]
    fn set_and_for_loops_render_with_loop_vars_and_fuel_cap() {
        let out = render(
            "{% set doubled = value | int * 2 %}{% if doubled > 5 %}{% set tag = 'big' %}{% else %}{% set tag = 'small' %}{% endif %}{{ tag }}:{{ doubled }}",
            "4",
        )
        .unwrap();
        assert_eq!(out, "big:8");

        let out = render(
            "{% for item in value_json %}{{ loop.index }}/{{ loop.index0 }}/{{ loop.revindex }}/{{ loop.revindex0 }}/{{ loop.first }}/{{ loop.last }}/{{ loop.length }}:{{ item }}{% if not loop.last %};{% endif %}{% endfor %}",
            r#"["a", "b", "c"]"#,
        )
        .unwrap();
        assert_eq!(out, "1/0/3/2/True/False/3:a;2/1/2/1/False/False/3:b;3/2/1/0/False/True/3:c");

        let out = render("{% for x in value_json %}{{ x }}{% else %}none{% endfor %}", "[]").unwrap();
        assert_eq!(out, "none");

        // Non-recursive nested loops report loop.depth=1 / loop.depth0=0 (matching Python Jinja2).
        let out = render(
            "{% for a in value_json %}{% for b in a %}{{ loop.depth }}:{{ loop.depth0 }}:{{ b }},{% endfor %}{% endfor %}",
            "[[1, 2], [3]]",
        )
        .unwrap();
        assert_eq!(out, "1:0:1,1:0:2,1:0:3,");

        // Loop variable does not leak into outer scope after {% endfor %}.
        assert!(vet("{% for x in value_json %}{{ x }}{% endfor %}{{ x }}", &["value_json"]).is_err());

        // Iterating over `none` raises like Python Jinja2 (unlike `Undefined`, which hits `{% else %}`).
        let err = render("{% for x in none %}{{ x }}{% else %}E{% endfor %}", "").unwrap_err();
        assert!(err.contains("NoneType"), "expected NoneType error, got: {err}");
        let err = render("{% for x in value_json.k %}{{ x }}{% else %}E{% endfor %}", r#"{"k": null}"#).unwrap_err();
        assert!(err.contains("NoneType"), "expected NoneType error, got: {err}");
        let out = render("{% for x in value_json.missing %}{{ x }}{% else %}E{% endfor %}", r#"{}"#).unwrap();
        assert_eq!(out, "E");

        // Shadowing `states` or home helpers in automation/script templates is refused loudly.
        assert!(vet_in_automation("{% set states = 'hi' %}{{ states.switch.a.state }}").is_err());
        assert!(vet_in_automation("{% set is_state = 'hi' %}{{ is_state('switch.a', 'on') }}").is_err());
        assert!(vet_in_automation("{% for now in [1] %}{{ now() }}{% endfor %}").is_err());

        // Silent O(N^3) loop bomb is terminated cleanly by MAX_TEMPLATE_FUEL.
        let bomb = "{% for a in value_json %}{% for b in value_json %}{% for c in value_json %}{% endfor %}{% endfor %}{% endfor %}";
        let payload = format!("[{}]", vec!["1"; 60].join(","));
        let err = render(bomb, &payload).unwrap_err();
        assert!(err.contains("fuel"), "expected fuel exhaustion error, got: {err}");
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

        /// `{% for %}` loop counters (`index`, `index0`, `revindex`, `revindex0`,
        /// `first`, `last`, `length`) obey exact Python Jinja invariants for any list.
        #[test]
        fn for_loop_metadata_invariants(items in proptest::collection::vec(0i32..100, 0..12)) {
            let payload = serde_json::to_string(&items).unwrap();
            let tpl = "{% for x in value_json %}{{ loop.index }},{{ loop.index0 }},{{ loop.revindex }},{{ loop.revindex0 }},{{ loop.first }},{{ loop.last }},{{ loop.length }},{{ x }}|{% else %}EMPTY{% endfor %}";
            let out = render(tpl, &payload).unwrap();
            if items.is_empty() {
                prop_assert_eq!(out, "EMPTY");
            } else {
                let n = items.len();
                let expected: String = items
                    .iter()
                    .enumerate()
                    .map(|(i, x)| {
                        format!(
                            "{},{},{},{},{},{},{},{}|",
                            i + 1,
                            i,
                            n - i,
                            n - i - 1,
                            if i == 0 { "True" } else { "False" },
                            if i + 1 == n { "True" } else { "False" },
                            n,
                            x
                        )
                    })
                    .collect();
                prop_assert_eq!(out, expected);
            }
        }
    }
}
