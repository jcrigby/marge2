//! Compares the YAML parsers tried for Marge; docs/yaml-parsers.md has what
//! it found. From this directory:
//!
//!   cargo run --release -- compare         the texts Home Assistant read
//!   cargo run --release -- fuzz [count]    texts damaged at random
//!   cargo run --release -- time            a large file, and deep nesting
//!   cargo run --release -- show FILE...    what each makes of a file
//!
//! The parsers are compared with `unsafe-libyaml`, as Marge wraps it, event
//! by event. An anchor's or a tag's name is not compared, only that a tag
//! is there.

#[allow(dead_code)]
#[path = "../../../crates/marge-core/src/yaml/events.rs"]
mod events;

use serde_json::Value;
use std::collections::BTreeMap;
use std::panic::catch_unwind;
use std::time::Instant;

const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../crates/marge-core/tests/data/yaml_vectors.json");

/// The events, one text each, or why the parser refused.
type Read = Result<Vec<String>, String>;
type Parser = fn(&str) -> Read;

const REFERENCE: (&str, Parser) = ("unsafe-libyaml", with_unsafe_libyaml);
const OTHERS: [(&str, Parser); 2] = [("libyaml-safer", with_libyaml_safer), ("saphyr-parser", with_saphyr)];

fn scalar(value: &str, plain: bool, tag: bool) -> String {
    format!("scalar {value:?} plain={plain} tag={tag}")
}

fn with_unsafe_libyaml(text: &str) -> Read {
    use events::Event;
    let (mut parser, mut out) = (events::Events::new(text), Vec::new());
    while let Some(event) = parser.next() {
        out.push(match event?.0 {
            Event::Bound | Event::StreamEnd => continue,
            Event::DocumentStart => "document".into(),
            Event::Alias { .. } => "alias".into(),
            Event::Scalar { value, plain, tag, .. } => scalar(&value, plain, tag.is_some()),
            Event::SequenceStart { tag, .. } => format!("list tag={}", tag.is_some()),
            Event::MappingStart { tag, .. } => format!("mapping tag={}", tag.is_some()),
            Event::End => "end".into(),
        });
    }
    Ok(out)
}

fn with_libyaml_safer(text: &str) -> Read {
    use libyaml_safer::{EventData, Parser, ScalarStyle};
    let (mut bytes, mut parser, mut out) = (text.as_bytes(), Parser::new(), Vec::new());
    parser.set_input_string(&mut bytes);
    loop {
        out.push(match parser.parse().map_err(|e| e.to_string())?.data {
            EventData::StreamEnd => return Ok(out),
            EventData::StreamStart { .. } | EventData::DocumentEnd { .. } => continue,
            EventData::DocumentStart { .. } => "document".into(),
            EventData::Alias { .. } => "alias".into(),
            EventData::Scalar { value, style, tag, .. } => scalar(&value, matches!(style, ScalarStyle::Plain), tag.is_some()),
            EventData::SequenceStart { tag, .. } => format!("list tag={}", tag.is_some()),
            EventData::MappingStart { tag, .. } => format!("mapping tag={}", tag.is_some()),
            EventData::SequenceEnd | EventData::MappingEnd => "end".into(),
        });
    }
}

fn with_saphyr(text: &str) -> Read {
    use saphyr_parser::{Event, Parser, ScalarStyle};
    let mut out = Vec::new();
    for event in Parser::new_from_str(text) {
        out.push(match event.map_err(|e| e.to_string())?.0 {
            Event::Nothing | Event::StreamStart | Event::StreamEnd | Event::DocumentEnd => continue,
            Event::DocumentStart(_) => "document".into(),
            Event::Alias(_) => "alias".into(),
            Event::Scalar(value, style, _, tag) => scalar(&value, matches!(style, ScalarStyle::Plain), tag.is_some()),
            Event::SequenceStart(_, tag) => format!("list tag={}", tag.is_some()),
            Event::MappingStart(_, tag) => format!("mapping tag={}", tag.is_some()),
            Event::SequenceEnd | Event::MappingEnd => "end".into(),
        });
    }
    Ok(out)
}

/// What the parser makes of the text, or its panic's message.
fn attempt(parser: Parser, text: &str) -> Result<Read, String> {
    catch_unwind(|| parser(text)).map_err(|p| {
        let message = p.downcast_ref::<&str>().map(|s| s.to_string()).or(p.downcast_ref::<String>().cloned());
        message.unwrap_or_else(|| "no message".into())
    })
}

/// How a parser's reading differs from the reference's, and the details.
fn difference(parser: Parser, text: &str, reference: &Read) -> Option<(String, String)> {
    match (attempt(parser, text), reference) {
        (Err(panic), _) => Some((format!("PANICS: {panic}"), String::new())),
        (Ok(Ok(a)), Ok(b)) if a != *b => {
            let first = a.iter().zip(b).find(|(a, b)| a != b).map_or_else(String::new, |(a, b)| format!("{a}, not {b}"));
            Some(("reads otherwise".into(), first))
        }
        (Ok(Err(why)), Ok(_)) => Some(("refuses what libyaml reads".into(), why)),
        (Ok(Ok(_)), Err(why)) => Some(("reads what libyaml refuses".into(), why.clone())),
        _ => None,
    }
}

fn compare(rows: &[(String, Value)]) {
    println!("{} texts read by Home Assistant's loader", rows.len());
    for (name, parser) in OTHERS {
        let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (text, _) in rows {
            if let Some((what, detail)) = difference(parser, text, &with_unsafe_libyaml(text)) {
                found.entry(what).or_default().push(format!("{text:?}  {detail}"));
            }
        }
        println!("\n{name}: {} differ from unsafe-libyaml", found.values().map(Vec::len).sum::<usize>());
        for (what, texts) in found {
            println!("  {what}: {}", texts.len());
            texts.iter().for_each(|t| println!("    {t}"));
        }
    }
    // Values, against Home Assistant's own; only texts whose every value
    // Marge can hold have them.
    let (mut same, mut otherwise, mut refused) = (0, Vec::new(), Vec::new());
    for (text, want) in rows {
        let Some(entries) = want.as_array() else { continue };
        let Some(want) = entries.iter().map(|e| e.get("value").cloned()).collect::<Option<Vec<_>>>() else { continue };
        match serde_yaml_ng::from_str::<Value>(text) {
            Err(why) => refused.push(format!("{text:?}  {why}")),
            // As text, so that 1 is not 1.0 and the order counts.
            Ok(got) if format!("{got:?}") == format!("{:?}", Value::Array(want.clone())) => same += 1,
            Ok(got) => otherwise.push(format!("{text:?}  {got}, not {}", Value::Array(want))),
        }
    }
    println!("\nserde_yaml_ng, values against Home Assistant's: {same} same");
    for (what, texts) in [("reads otherwise", otherwise), ("refuses", refused)] {
        println!("  {what}: {}, among them", texts.len());
        texts.iter().step_by((texts.len() / 20).max(1)).for_each(|t| println!("    {t}"));
    }
}

/// SplitMix64, always from the same seed, so that a run can be repeated.
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
}

/// Join one or two of the texts and make one to six edits to them.
fn fuzz(rows: &[(String, Value)], count: usize) {
    let characters: Vec<char> = "!!&*[]{},:-?|>#%@`'\"\\ \n\n\t<=~ab01.é".chars().collect();
    let mut random = Random(7);
    let mut found: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for _ in 0..count {
        let mut text: Vec<char> = rows[random.below(rows.len())].0.chars().collect();
        if random.below(2) == 0 {
            text.extend(rows[random.below(rows.len())].0.chars());
        }
        for _ in 0..=random.below(6) {
            let (at, what) = (random.below(text.len() + 1), random.below(3));
            if what == 0 && at < text.len() {
                text.remove(at);
            } else if what == 1 && at < text.len() {
                text[at] = characters[random.below(characters.len())];
            } else {
                text.insert(at, characters[random.below(characters.len())]);
            }
        }
        let text: String = text.into_iter().collect();
        let reference = with_unsafe_libyaml(&text);
        for (name, parser) in OTHERS {
            if let Some((what, _)) = difference(parser, &text, &reference) {
                let entry = found.entry(format!("{name} {what}")).or_insert((0, text.clone()));
                entry.0 += 1;
                if text.len() < entry.1.len() {
                    entry.1.clone_from(&text);
                }
            }
        }
    }
    println!("{count} damaged texts");
    for (what, (times, shortest)) in found {
        println!("{times:7}  {what}\n         shortest: {shortest:?}");
    }
}

fn time(rows: &[(String, Value)]) {
    let agreed = |text: &str| {
        text.starts_with("- ")
            && !text.contains(['&', '*', '%'])
            && !["---", "..."].iter().any(|mark| text.contains(mark))
            && [REFERENCE, OTHERS[0], OTHERS[1]].iter().all(|(_, p)| matches!(attempt(*p, text), Ok(Ok(_))))
    };
    let texts: Vec<&str> = rows.iter().map(|(text, _)| text.as_str()).filter(|text| agreed(text)).collect();
    let large: String = texts.iter().copied().cycle().take(60_000).collect();
    for (what, text) in [("large file", large), ("5,000 open brackets", "[".repeat(5_000)), ("20,000 open brackets", "[".repeat(20_000))] {
        println!("{what}, {} bytes", text.len());
        for (name, parser) in [REFERENCE, OTHERS[0], OTHERS[1]] {
            let begun = Instant::now();
            let read = parser(&text);
            println!("  {name:15} {:9.2?}  {}", begun.elapsed(), read.map_or_else(|why| why, |e| format!("{} events", e.len())));
        }
    }
}

fn show(path: &str) {
    let text = std::fs::read_to_string(path).expect("the file can be read as UTF-8");
    println!("{path}: {text:?}");
    for (name, parser) in [REFERENCE, OTHERS[0], OTHERS[1]] {
        match attempt(parser, &text) {
            Err(panic) => println!("  {name} PANICS: {panic}"),
            Ok(Err(why)) => println!("  {name} refuses: {why}"),
            Ok(Ok(events)) => println!("  {name} reads: {}", events.join(", ")),
        }
    }
}

fn main() {
    // Panics are what is looked for; they are reported with their texts.
    std::panic::set_hook(Box::new(|_| {}));
    let rows = || -> Vec<(String, Value)> {
        let vectors: Value = serde_json::from_str(&std::fs::read_to_string(VECTORS).unwrap()).unwrap();
        vectors["yaml"].as_array().unwrap().iter().map(|r| (r[0].as_str().unwrap().into(), r[1].clone())).collect()
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["compare"] => compare(&rows()),
        ["fuzz"] => fuzz(&rows(), 300_000),
        ["fuzz", count] if count.parse::<usize>().is_ok() => fuzz(&rows(), count.parse().unwrap()),
        ["time"] => time(&rows()),
        ["show", ref files @ ..] if !files.is_empty() => files.iter().for_each(|f| show(f)),
        _ => {
            eprintln!("usage: yaml-compare compare | fuzz [count] | time | show FILE...");
            std::process::exit(2);
        }
    }
}
