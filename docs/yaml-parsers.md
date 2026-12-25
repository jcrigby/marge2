# YAML parsers tried for Marge

Marge has to read `automations.yaml` as Home Assistant does. Home Assistant
uses PyYAML on the C library libyaml, which follows YAML 1.1. Four Rust
crates were tried. This says how each failed, so that the choice can be
judged and need not be tried again blind.

| Crate | Last release | Outcome |
|---|---|---|
| `serde_yaml_ng` 0.10.0 | May 2024 | Replaced: hides whether text was quoted |
| `saphyr-parser` 0.4.1 | November 2026 | Rejected: refuses some files, and changes a value |
| `libyaml-safer` 0.3.0 | December 2025 | Rejected: crashes on ordinary files |
| `unsafe-libyaml` 0.2.11 | March 2024 | **In use**: reads as libyaml does; unsafe code, archived |

## How they were compared

Measured on 2026-12-25 with the versions above.

- **Texts from Home Assistant.** The 13,094 texts in
  `crates/marge-core/tests/data/yaml_vectors.json`, which Home Assistant's
  own loader has read. Most are about numbers and unquoted words, so the
  counts below say what goes wrong, not how often a real file would.
- **Damaged texts.** 300,000 made from those by joining and by up to six
  random edits, to find crashes.

`saphyr-parser` and `libyaml-safer` were compared with `unsafe-libyaml`
event by event: structure, values, whether text was unquoted, and whether
a tag was there. `serde_yaml_ng` gives only values, so its values were
compared with Home Assistant's. `tools/yaml-compare` is the program; it is
apart from Marge's build, and always damages the texts the same way:

    cd tools/yaml-compare
    cargo run --release -- compare
    cargo run --release -- fuzz
    cargo run --release -- time
    cargo run --release -- show some-file.yaml

## serde_yaml_ng

Marge used it first. It reads unquoted text by YAML 1.2, and by the time
Marge has the value it can no longer tell `on` from `"on"`. So this cannot
be put right afterwards.

| Text | Home Assistant | `serde_yaml_ng` |
|---|---|---|
| `on` | true | the text `on` |
| `10:30` | 630 | the text `10:30` |
| `1_867_` | 1867 | the text `1_867_` |

Of the 12,391 texts whose every value Marge can hold, it read 10,418 the
same, 1,959 otherwise, and refused 14. It stands on `unsafe-libyaml`
itself, so leaving it added no dependency.

## saphyr-parser

Pure Rust, no unsafe code needed in Marge, and actively released. It
follows YAML 1.2, whose grammar is stricter in places and looser in others.
No crash was found.

**It refuses what Home Assistant reads:**

| Text | Its reason |
|---|---|
| `- a: [` then `  ]` on the next line | invalid indentation |
| `- [a,` then `b]` on the next line | invalid indentation in flow construct |
| `- [-, 1]` | plain scalar cannot start with '-' |

A list closed at its key's indentation is fine if it has something in it,
so this is rarer than it looks.

**It reads something else, with no error:**

| Text | Home Assistant's parser | `saphyr-parser` |
|---|---|---|
| `- a: \|` then `    hello`, with no newline at the end of the file | `hello` | `hello` and a newline |
| `- [?a, 1]` | a mapping with the key `a` | the text `?a` |

The first is the worst of these: the value is changed silently.

**It reads what libyaml refuses:** 16 of the texts, among them `- [:a, 1]`,
`- [|, 1]`, a tab after `-`, and control characters. Home Assistant's second
loader takes three of the 16; for the rest Marge would accept a file that
Home Assistant rejects.

On the 13,094 texts it differs from libyaml in 24: one read otherwise,
seven refused (four of them an alias to nothing, which Home Assistant
refuses as well), and 16 read that libyaml refuses.

*A correction.* The first trial reported 938 differences. That was the
whole reader, whose handling of tags was unfinished then; most of the 938
were Marge's own. The parser accounts for the 24 above.

## libyaml-safer

A port of `unsafe-libyaml` to safe Rust, and the closest to what Marge
needs. Except for its crashes it agreed with libyaml on all 13,094 texts.
On the damaged ones it differed otherwise in 3, each a file beginning with
a byte-order mark, where it reads what `unsafe-libyaml` refuses.

It has three places that panic rather than return an error:

| Text | Panic | Home Assistant's parser |
|---|---|---|
| A block text (`\|` or `>`) that ends the file with no final newline | `unexpected end of input` | reads it |
| `- [!a, 1]`, a tag directly before a comma | `TODO: What is expected here?` | reads the structure |
| `- "abc\`, a file ending in a backslash inside double quotes | `Option::unwrap()` on `None` | refuses it with a message |

The first decides it: many editors save a file without a final newline, and
an automation with a long description or message at the end is ordinary. The
third is what a file cut off while being written can look like.

The first two are open in its issue tracker since August 2024 (issues 6 and
7). The third was not among its open issues when looked at. In all, 402 of
the 300,000 damaged texts crashed it: 284 at the tag, 88 at the end of
input, 30 at the backslash.

It is also slower on deep nesting: 0.63 s for 20,000 open brackets, against
0.06 s. Marge refuses nesting beyond 128 levels first, so that does not
matter here.

## unsafe-libyaml, the one in use

libyaml's C code translated to Rust by a tool. It gives the events the
oracle's parser gives. With Marge's reader on top, 13,090 of the 13,094
texts come out as in Home Assistant, and none crashed it. Its costs:

- **Unsafe code.** Marge wraps it in one small module,
  `crates/marge-core/src/yaml/events.rs`, the only place where the build
  allows unsafe code.
- **No upstream.** Archived in March 2024; RustSec lists it as unmaintained
  (RUSTSEC-2024-0449). An older advisory about unaligned writes on 32-bit
  platforms (RUSTSEC-2023-0075) is worth reading again before any embedded
  use.
- **Four texts refused** that Home Assistant's second, slower loader
  accepts. They are listed in `READ_BY_THE_SECOND_LOADER` in
  `crates/marge-core/src/yaml.rs`.
- **A byte-order mark.** A file that begins with one, as some Windows
  editors write, is refused if it has more than one entry: `did not find
  expected <document start>`. Home Assistant reads it. This is a fault in
  Marge, found while writing this and not yet fixed.

## If the choice is opened again

- **A repaired `libyaml-safer`** would remove the unsafe code. Three crash
  sites are known; it would need the fixes, upstream or in a copy, and then
  the same comparison and fuzzing.
- **`saphyr-parser`** would need the lost cases above accepted as known
  differences from Home Assistant, or changed upstream.
- **Whatever the parser**, `yaml_as_on_the_oracle` in
  `crates/marge-core/src/yaml.rs` checks the result against Home Assistant.
  Its texts have no block text that ends the file without a newline, and
  their one byte-order mark is in a file with a single entry, which is why
  neither fault showed before; add both first.
- Seen in the registry and not tried: `rs-libyaml`, `libyaml-rs`,
  `unsafe-libyaml-norway`, `yaml-rust2`.
