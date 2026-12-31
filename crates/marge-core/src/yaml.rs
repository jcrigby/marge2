//! Reading `automations.yaml` as the oracle does.
//!
//! The oracle's loader follows YAML 1.1 in what unquoted text means: `on`
//! is true, `10:30` is the number 630 in base sixty, `010` is eight. The
//! parser underneath is the oracle's, libyaml; it gives each scalar with
//! how it was written, and
//! [`plain`] decides what an unquoted one is, by the rules of the oracle's
//! loader (PyYAML's resolver and constructor).
//!
//! What JSON cannot hold as the oracle holds it (dates, numbers beyond 64
//! bits, NaN and infinities, mapping keys that are not text) and tags such
//! as `!secret` fail only the entry of the list they are in.

#[allow(unsafe_code)]
mod events;

use std::collections::HashMap;
use std::rc::Rc;

use events::{Event, Events};
use serde_json::{Map, Number, Value};

/// What a file holds, as far as a list of automations is concerned.
#[derive(Debug, PartialEq)]
pub enum Document {
    Empty,
    /// The entries, or why one cannot be held.
    List(Vec<Result<Value, String>>),
    Other,
}

/// What a file holds, as far as a mapping of named entries (`scripts.yaml`) is concerned.
#[derive(Debug, PartialEq)]
pub enum MappingDocument {
    Empty,
    /// Ordered `(key, entry)` pairs; per-entry YAML errors only fail that entry.
    Mapping(Vec<(String, Result<Value, String>)>),
    Other,
}

/// How deep lists and mappings may nest, aliases followed.
const DEEPEST: usize = 128;
/// How much a file may come to with its aliases written out: one for each
/// value, and one for each 32 bytes of its text.
const LARGEST: usize = 1_000_000;

enum Node {
    Held(Value),
    /// An unquoted `<<`, which as a mapping key merges other mappings in.
    Merge,
    /// An unquoted `=`, which is text as a mapping key and nothing else.
    Equals,
    Unheld(String),
    List(Vec<Rc<Node>>, usize),
    Mapping(Entries, usize),
}

type Entries = Vec<(Rc<Node>, Rc<Node>)>;

impl Node {
    fn depth(&self) -> usize {
        match self {
            Node::List(_, depth) | Node::Mapping(_, depth) => *depth,
            _ => 0,
        }
    }
}

/// Why reading stopped: for one entry, or for the whole file.
enum Stop {
    Entry(String),
    File(String),
}

/// What is left of [`LARGEST`].
struct Budget(usize);

impl Budget {
    fn spend(&mut self, n: usize) -> Result<(), String> {
        self.0 = self.0.checked_sub(n).ok_or("too large with its aliases written out")?;
        Ok(())
    }
}

/// A list or mapping whose end has not been read.
struct Open {
    anchor: Option<String>,
    tag: Option<String>,
    mapping: bool,
    children: Vec<Rc<Node>>,
}

pub fn read(text: &str) -> Result<Document, String> {
    let mut budget = Budget(LARGEST);
    let Some(root) = tree(text, &mut budget)? else { return Ok(Document::Empty) };
    let entries = match &*root {
        Node::Held(Value::Null) => return Ok(Document::Empty),
        Node::List(entries, _) => entries,
        Node::Unheld(why) => return Err(why.clone()),
        _ => return Ok(Document::Other),
    };
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        out.push(match value(entry, &mut budget) {
            Ok(v) => Ok(v),
            Err(Stop::Entry(why)) => Err(why),
            Err(Stop::File(why)) => return Err(why),
        });
    }
    Ok(Document::List(out))
}

/// Read a top-level YAML mapping (such as `scripts.yaml`) with per-entry error
/// isolation: an unheld tag or unsupported scalar inside one entry only fails
/// that entry, not the whole file. Duplicate keys keep the last value in the
/// place of the first, matching PyYAML.
pub fn read_mapping(text: &str) -> Result<MappingDocument, String> {
    let mut budget = Budget(LARGEST);
    let Some(root) = tree(text, &mut budget)? else { return Ok(MappingDocument::Empty) };
    let entries = match &*root {
        Node::Held(Value::Null) => return Ok(MappingDocument::Empty),
        Node::Mapping(entries, _) => entries,
        Node::Unheld(why) => return Err(why.clone()),
        _ => return Ok(MappingDocument::Other),
    };
    let mut last: HashMap<String, &Node> = HashMap::with_capacity(entries.len());
    let mut order: Vec<Result<String, String>> = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        let key = match &**k {
            Node::Held(Value::String(s)) => s.clone(),
            Node::Equals => "=".to_string(),
            _ => {
                order.push(Err("a mapping key that is not text is not implemented".into()));
                continue;
            }
        };
        if last.insert(key.clone(), v).is_none() {
            order.push(Ok(key));
        }
    }
    let mut out = Vec::with_capacity(order.len());
    for item in order {
        match item {
            Ok(key) => {
                let node = last[&key];
                let entry = match value(node, &mut budget) {
                    Ok(v) => Ok(v),
                    Err(Stop::Entry(why)) => Err(why),
                    Err(Stop::File(why)) => return Err(why),
                };
                out.push((key, entry));
            }
            Err(why) => out.push(("<invalid key>".into(), Err(why))),
        }
    }
    Ok(MappingDocument::Mapping(out))
}

/// The file's one document, if it has one.
fn tree(text: &str, budget: &mut Budget) -> Result<Option<Rc<Node>>, String> {
    let mut events = Events::new(text);
    let mut root = None;
    let mut open: Vec<Open> = Vec::new();
    // By name; `None` while what it names is still being read.
    let mut anchors: HashMap<String, Option<Rc<Node>>> = HashMap::new();
    while let Some(event) = events.next() {
        let (event, line) = event?;
        if let Event::Scalar { anchor: Some(name), .. }
        | Event::SequenceStart { anchor: Some(name), .. }
        | Event::MappingStart { anchor: Some(name), .. } = &event
            && anchors.insert(name.clone(), None).is_some()
        {
            return Err(format!("the anchor {name:?} is given twice, at line {line}"));
        }
        let mut start = |anchor, tag: Option<String>, mapping| {
            open.push(Open {
                anchor,
                tag: other_tag(tag.as_deref(), if mapping { "map" } else { "seq" }),
                mapping,
                children: Vec::new(),
            });
            if open.len() > DEEPEST { Err(too_deep(line)) } else { Ok(()) }
        };
        let (node, anchor) = match event {
            Event::Bound | Event::StreamEnd => continue,
            Event::DocumentStart if root.is_some() => return Err(format!("a second document at line {line}")),
            Event::DocumentStart => continue,
            Event::SequenceStart { anchor, tag } => {
                start(anchor, tag, false)?;
                continue;
            }
            Event::MappingStart { anchor, tag } => {
                start(anchor, tag, true)?;
                continue;
            }
            Event::End => {
                let ended = open.pop().ok_or("an end without a start")?;
                (close(ended.tag, ended.mapping, ended.children, budget)?, ended.anchor)
            }
            Event::Alias { anchor } => {
                let named = anchors.get(&anchor).cloned().flatten();
                (named.ok_or_else(|| format!("nothing for the alias {anchor:?} at line {line}"))?, None)
            }
            Event::Scalar { anchor, tag, value, plain } => (Rc::new(scalar(value, plain, tag.as_deref())), anchor),
        };
        if node.depth() > DEEPEST {
            return Err(too_deep(line));
        }
        if let Some(name) = anchor {
            anchors.insert(name, Some(node.clone()));
        }
        match open.last_mut() {
            Some(parent) => parent.children.push(node),
            None => root = Some(node),
        }
    }
    Ok(root)
}

fn too_deep(line: u64) -> String {
    format!("nested more than {DEEPEST} deep at line {line}")
}

const TAGS: &str = "tag:yaml.org,2002:";

/// Why a tag that asks for something other than the plain kind `own` cannot
/// be followed.
fn other_tag(tag: Option<&str>, own: &str) -> Option<String> {
    let tag = tag.filter(|t| *t != "!" && t.strip_prefix(TAGS) != Some(own))?;
    Some(format!("the tag {tag} is not implemented"))
}

fn close(tag: Option<String>, mapping: bool, children: Vec<Rc<Node>>, budget: &mut Budget) -> Result<Rc<Node>, String> {
    if let Some(why) = tag {
        return Ok(Rc::new(Node::Unheld(why)));
    }
    let depth = 1 + children.iter().map(|c| c.depth()).max().unwrap_or(0);
    if !mapping {
        return Ok(Rc::new(Node::List(children, depth)));
    }
    // What `<<` merges in goes before the mapping's own entries, which so
    // take its place; of several mappings the first named wins.
    let (mut merged, mut own) = (Entries::new(), Entries::new());
    let mut children = children.into_iter();
    while let (Some(key), Some(value)) = (children.next(), children.next()) {
        if !matches!(*key, Node::Merge) {
            own.push((key, value));
            continue;
        }
        let from: Vec<&Rc<Node>> = match &*value {
            Node::List(several, _) => several.iter().rev().collect(),
            _ => vec![&value],
        };
        for node in from {
            let Node::Mapping(entries, _) = &**node else {
                return Ok(Rc::new(Node::Unheld("`<<` merges something that is not a mapping".into())));
            };
            budget.spend(entries.len())?;
            merged.extend(entries.iter().cloned());
        }
    }
    merged.append(&mut own);
    Ok(Rc::new(Node::Mapping(merged, depth)))
}

fn value(node: &Node, budget: &mut Budget) -> Result<Value, Stop> {
    let size = if let Node::Held(Value::String(s)) = node { s.len() / 32 } else { 0 };
    budget.spend(1 + size).map_err(Stop::File)?;
    Ok(match node {
        Node::Held(v) => v.clone(),
        Node::Unheld(why) => return Err(Stop::Entry(why.clone())),
        Node::Merge | Node::Equals => return Err(Stop::Entry("an unquoted `<<` or `=` is not a value".into())),
        Node::List(items, _) => Value::Array(items.iter().map(|n| value(n, budget)).collect::<Result<_, _>>()?),
        Node::Mapping(entries, _) => {
            // Of a key given twice the last value counts, in the place of
            // the first, and what the others hold does not matter.
            let mut last: HashMap<&str, &Node> = HashMap::with_capacity(entries.len());
            let mut out = Map::new();
            for (key, v) in entries {
                let key = match &**key {
                    Node::Held(Value::String(s)) => s,
                    Node::Equals => "=",
                    _ => return Err(Stop::Entry("a mapping key that is not text is not implemented".into())),
                };
                if last.insert(key, v).is_none() {
                    out.insert(key.into(), Value::Null);
                }
            }
            for (key, held) in &mut out {
                *held = value(last[key.as_str()], budget)?;
            }
            Value::Object(out)
        }
    })
}

fn scalar(text: String, unquoted: bool, tag: Option<&str>) -> Node {
    let kind = match tag {
        // `!` with nothing after it is empty text, not null.
        Some("!") if text.is_empty() => "str",
        None | Some("!") if unquoted => return plain(&text),
        None | Some("!") => "str",
        Some(tag) => tag.strip_prefix(TAGS).unwrap_or(tag),
    };
    // A kind named by a tag holds quoted text to it too, and `!!int` takes
    // any whole numbers between colons.
    let read = match whole(&text, true) {
        Some(n) if kind == "int" => n.map_or_else(|| Node::Unheld(String::new()), Node::Held),
        _ => plain(&text),
    };
    match (kind, read) {
        ("str", _) => Node::Held(text.into()),
        ("null", _) => Node::Held(Value::Null),
        ("bool", Node::Held(v @ Value::Bool(_))) => Node::Held(v),
        ("int", Node::Held(Value::Number(n))) if !n.is_f64() => Node::Held(Value::Number(n)),
        ("float", Node::Held(Value::Number(n))) => {
            Node::Held(n.as_f64().and_then(Number::from_f64).map_or(Value::Number(n), Value::Number))
        }
        _ => Node::Unheld(format!("{text:?} with the tag {} is not implemented", tag.unwrap_or_default())),
    }
}

/// What unquoted text is.
fn plain(text: &str) -> Node {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => return Node::Held(Value::Null),
        "yes" | "Yes" | "YES" | "true" | "True" | "TRUE" | "on" | "On" | "ON" => return Node::Held(true.into()),
        "no" | "No" | "NO" | "false" | "False" | "FALSE" | "off" | "Off" | "OFF" => return Node::Held(false.into()),
        "<<" => return Node::Merge,
        "=" => return Node::Equals,
        _ => {}
    }
    if let Some(n) = whole(text, false) {
        return n.map_or_else(|| Node::Unheld("a whole number beyond 64 bits is not implemented".into()), Node::Held);
    }
    if let Some(n) = fraction(text) {
        return match Number::from_f64(n) {
            Some(n) => Node::Held(Value::Number(n)),
            None => Node::Unheld("NaN or an infinity is not implemented".into()),
        };
    }
    if date(text) {
        return Node::Unheld(format!("{text} without quotes is a date, which is not implemented"));
    }
    Node::Held(text.into())
}

fn unsigned(text: &str) -> (bool, &str) {
    match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    }
}

/// One or more characters, each a digit of `radix` or an underscore.
fn digits(text: &str, radix: u32) -> bool {
    !text.is_empty() && text.chars().all(|c| c == '_' || c.is_digit(radix))
}

/// A decimal digit, then more or underscores.
fn number(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_digit()) && digits(text, 10)
}

/// `[0-5]?[0-9]`, what follows a colon in base sixty.
fn sixtieth(text: &str) -> bool {
    matches!(text.as_bytes(), [b'0'..=b'9'] | [b'0'..=b'5', b'0'..=b'9'])
}

/// `text` as a whole number, if it is written as one; `Some(None)` if it
/// is one that JSON does not hold. With `loose`, what follows a colon may
/// be sixty or more.
fn whole(text: &str, loose: bool) -> Option<Option<Value>> {
    let (negative, body) = unsigned(text);
    let (radix, body) = if let Some(rest) = body.strip_prefix("0b").filter(|r| digits(r, 2)) {
        (2, rest)
    } else if let Some(rest) = body.strip_prefix("0x").filter(|r| digits(r, 16)) {
        (16, rest)
    } else if body == "0" || (body.starts_with('0') && digits(body, 8)) {
        (8, body)
    } else {
        let (first, rest) = body.split_once(':').map_or((body, None), |(f, r)| (f, Some(r)));
        if !number(first) || first.starts_with('0') || !rest.is_none_or(|r| r.split(':').all(|p| sixtieth(p) || (loose && digits(p, 10)))) {
            return None;
        }
        (10, body)
    };
    let mut total = 0i128;
    for part in body.split(':') {
        let part = i128::from_str_radix(&part.replace('_', ""), radix).ok();
        match part.and_then(|p| total.checked_mul(60)?.checked_add(p)) {
            Some(t) => total = t,
            None => return Some(None),
        }
    }
    let total = if negative { -total } else { total };
    Some(i64::try_from(total).map(Value::from).or_else(|_| u64::try_from(total).map(Value::from)).ok())
}

/// `text` as a number with a point, if it is written as one.
fn fraction(text: &str) -> Option<f64> {
    let (negative, body) = unsigned(text);
    let sign = if negative { -1.0 } else { 1.0 };
    if matches!(body, ".inf" | ".Inf" | ".INF") {
        return Some(sign * f64::INFINITY);
    }
    if matches!(text, ".nan" | ".NaN" | ".NAN") {
        return Some(f64::NAN);
    }
    let (before, after) = body.split_once('.')?;
    let whole_after = after.is_empty() || digits(after, 10);
    if let Some((first, rest)) = before.split_once(':') {
        if !number(first) || !rest.split(':').all(sixtieth) || !whole_after {
            return None;
        }
        // From the last part back, as the oracle adds them.
        let (mut total, mut base) = (0.0, 1.0);
        for part in body.rsplit(':') {
            total += part.replace('_', "").parse::<f64>().ok()? * base;
            base *= 60.0;
        }
        return Some(sign * total);
    }
    let mantissa = match after.find(['e', 'E']) {
        Some(e) => {
            // An exponent has a sign, or it is text.
            let exponent = after[e + 1..].strip_prefix(['+', '-'])?;
            if exponent.is_empty() || !exponent.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            &after[..e]
        }
        None => after,
    };
    let written = if before.is_empty() {
        // Nothing before the point: no sign either, and a digit after it.
        body == text && number(mantissa)
    } else {
        number(before) && (mantissa.is_empty() || digits(mantissa, 10))
    };
    written.then(|| body.replace('_', "").parse::<f64>().ok()).flatten().map(|n| sign * n)
}

/// Whether `text` is written as a date, or a date and a time.
fn date(text: &str) -> bool {
    /// Take `least` to `most` digits off the front.
    fn take(text: &str, least: usize, most: usize) -> Option<&str> {
        let n = text.bytes().take(most).take_while(u8::is_ascii_digit).count();
        (n >= least).then(|| &text[n..])
    }
    let day = |short: usize| {
        let rest = take(text, 4, 4)?.strip_prefix('-')?;
        let rest = take(rest, short, 2)?.strip_prefix('-')?;
        take(rest, short, 2)
    };
    if day(2) == Some("") {
        return true;
    }
    let timed = || {
        let rest = day(1)?;
        let blank = [' ', '\t'];
        let rest = match rest.strip_prefix(['T', 't']) {
            Some(rest) => rest,
            None if rest.starts_with(blank) => rest.trim_start_matches(blank),
            None => return None,
        };
        let rest = take(rest, 1, 2)?.strip_prefix(':')?;
        let rest = take(rest, 2, 2)?.strip_prefix(':')?;
        let mut rest = take(rest, 2, 2)?;
        if let Some(fraction) = rest.strip_prefix('.') {
            rest = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
        }
        if rest.is_empty() {
            return Some(());
        }
        let zone = rest.trim_start_matches(blank);
        if zone == "Z" {
            return Some(());
        }
        let rest = take(zone.strip_prefix(['+', '-'])?, 1, 2)?;
        let rest = match rest.strip_prefix(':') {
            Some(minutes) => take(minutes, 2, 2)?,
            None => rest,
        };
        rest.is_empty().then_some(())
    };
    timed().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn entries(text: &str) -> Vec<Result<Value, String>> {
        match read(text).unwrap() {
            Document::List(e) => e,
            other => panic!("not a list: {other:?}"),
        }
    }

    /// Every text read by the oracle's loader reads the same here. Where
    /// the oracle's value is one Marge does not hold, or the oracle refuses
    /// the file over a value in it, Marge refuses the entry or the file.
    /// Marked in the vectors are texts that only the oracle's second loader
    /// reads: Marge refuses those, and says so.
    #[test]
    fn yaml_as_on_the_oracle() {
        let (held, refused) = compare(include_str!("../tests/data/yaml_vectors.json"));
        assert!(held > 10_000 && refused > 100, "only {held} read and {refused} refused");
    }

    /// What `scripts/miri.sh` runs, to find memory errors in the parser.
    #[test]
    fn a_sample_of_yaml_as_on_the_oracle() {
        let (held, refused) = compare(include_str!("../tests/data/yaml_vectors_sample.json"));
        assert!(held > 200 && refused > 50, "only {held} read and {refused} refused");
    }

    /// How many of the vectors were read and how many refused, all as on
    /// the oracle.
    fn compare(vectors: &str) -> (usize, usize) {
        let v: Value = serde_json::from_str(vectors).unwrap();
        assert_eq!(v["home_assistant"], crate::HA_VERSION, "vectors are from another release; regenerate them");
        let (mut held, mut refused, mut wrong) = (0, 0, Vec::new());
        for row in v["yaml"].as_array().unwrap() {
            let (text, want) = (row[0].as_str().unwrap(), &row[1]);
            let got = read(text);
            let same = match (&got, want) {
                (got, _) if row[2] == "second loader" => got.as_ref().is_err_and(|e| e.ends_with(events::SECOND_LOADER_NOTE)),
                (Err(_), Value::Null) => true,
                (Ok(Document::List(e)), Value::Null) => e.iter().any(Result::is_err),
                // Not a list, so refused whatever else is wrong with it.
                (Ok(Document::Other), Value::Null) => true,
                (Err(_), Value::String(s)) => s == "other",
                (Ok(Document::Empty), Value::String(s)) => s == "empty",
                (Ok(Document::Other), Value::String(s)) => s == "other",
                (Ok(Document::List(e)), Value::Array(w)) => {
                    e.len() == w.len()
                        && e.iter().zip(w).all(|(e, w)| match e {
                            // As text, so that 1 is not 1.0 and the order counts.
                            Ok(v) => format!("{:?}", w["value"]) == format!("{v:?}"),
                            // `!!int '5 '`, which Python's int() takes.
                            Err(why) => w.get("value").is_none() || why.contains(" with the tag "),
                        })
                }
                _ => false,
            };
            if same {
                *(if want.is_null() { &mut refused } else { &mut held }) += 1;
            } else {
                wrong.push(format!("{text:?}: oracle {want}, Marge {got:?}"));
            }
        }
        assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong[..wrong.len().min(60)].join("\n"));
        (held, refused)
    }

    #[test]
    fn what_cannot_be_held_fails_only_its_entry() {
        let e = entries("- 99999999999999999999\n- {delay: 5}\n- {2: z}\n- .nan\n- !secret x\n- 2026-12-24\n- [!input y]\n- 7\n");
        assert_eq!(e.iter().map(Result::is_ok).collect::<Vec<_>>(), [false, true, false, false, false, false, false, true]);
        assert_eq!(e[1], Ok(json!({"delay": 5})));
    }

    #[test]
    fn a_file_that_grows_without_end_is_refused() {
        let mut lists = String::from("- &a0 [x, x]\n");
        let mut merges = String::from("- &a0 {k: x}\n");
        let mut nested = String::from("- &a0 [x]\n");
        for i in 1..200 {
            let before = i - 1;
            lists += &format!("- &a{i} [*a{before}, *a{before}]\n");
            merges += &format!("- &a{i} {{<<: [*a{before}, *a{before}]}}\n");
            nested += &format!("- &a{i} [*a{before}]\n");
        }
        let long = format!("- &a {}\n- [{}]\n", "x".repeat(100_000), "*a, ".repeat(1000));
        for text in [lists, merges, nested, long, "[".repeat(100_000), "- &a [*a]\n".into()] {
            assert!(read(&text).is_err(), "{}", &text[..40.min(text.len())]);
        }
    }

    #[test]
    fn read_mapping_isolates_entries_and_resolves_duplicate_keys() {
        assert_eq!(read_mapping(""), Ok(MappingDocument::Empty));
        assert_eq!(read_mapping("~\n"), Ok(MappingDocument::Empty));
        assert_eq!(read_mapping("- a\n- b\n"), Ok(MappingDocument::Other));
        let Ok(MappingDocument::Mapping(entries)) =
            read_mapping("good:\n  sequence: []\n123:\n  sequence: []\nbad:\n  x: !secret foo\ngood:\n  alias: Second\n")
        else {
            panic!("expected mapping");
        };
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].0, "good");
        assert_eq!(entries[0].1, Ok(json!({"alias": "Second"})));
        assert!(entries[1].1.is_err());
        assert_eq!(entries[2].0, "bad");
        assert!(entries[2].1.is_err());
    }

    proptest! {
        /// No text stops the reader with a panic.
        #[test]
        fn any_text_is_read_or_refused(text in "[-a-z0-9 :\n\\[\\]{}&*!|>'\"#,.<~?%@\t]{0,60}") {
            let _ = read(&text);
            let _ = read_mapping(&text);
        }

        /// JSON is YAML, so what is quoted or a number comes back.
        #[test]
        fn json_comes_back(words in proptest::collection::vec(("[a-z]{1,8}", "[ -~]{0,12}", any::<i64>()), 0..6)) {
            let v: Vec<Value> = words.iter().map(|(k, s, n)| json!({k: s, "n": [n, null, true]})).collect();
            prop_assert_eq!(read(&json!(v).to_string()), Ok(Document::List(v.into_iter().map(Ok).collect())));
        }
    }
}
