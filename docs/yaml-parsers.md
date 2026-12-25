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
| `unsafe-libyaml` 0.2.11 | March 2024 | **In use**, from a copy in `vendor/`: reads as libyaml does; unsafe code |

## How they were compared

Measured on 2026-12-25 with the versions above.

- **Texts from Home Assistant.** The 13,094 texts then in
  `crates/marge-core/tests/data/yaml_vectors.json` (at commit `b1d088e`;
  there are more now), which Home Assistant's own loader has read. Most are about numbers and unquoted words, so the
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

The first run made this look rare. The vectors added since hold whole
automations, and there it refuses 316 texts over indentation: a list over
several lines whose items or closing bracket stand no further in than its
key, which people do write. Of today's 19,883 texts 486 differ, 45 of them
read otherwise.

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

On the first 13,094 texts it differs from libyaml in 24: one read otherwise,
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

libyaml's C code translated to Rust by a tool, so it reads as the oracle's
parser does by construction. The review in `docs/review-yaml-2026-12-25.md`
advised keeping it and turning the worries about it into checks:

- **No upstream.** Archived in March 2024; RustSec lists it as unmaintained
  (RUSTSEC-2024-0449). Marge carries the source in `vendor/unsafe-libyaml`,
  so a fault found is fixed there.
- **Unsafe code.** It is in that copy and in the module that wraps it,
  `crates/marge-core/src/yaml/events.rs`, and nowhere else: without its
  feature `yaml` the core builds with unsafe code forbidden, which
  `scripts/verify.sh` checks. `scripts/miri.sh` runs the reader over 400
  odd texts, damaged ones among them, on a 64-bit and a 32-bit target, and
  CI does so on every push to main and every pull request.
- **What that found.** One fault, in Marge's wrapper and not the parser: it
  moved a `Box` that libyaml keeps pointers into, which Rust's rules do not
  allow though the memory stays in place. Fixed. The older advisory about
  unaligned writes on 32-bit platforms (RUSTSEC-2023-0075) does not show on
  the 32-bit target, where alignment is checked strictly.

### Where it still differs from Home Assistant

About 20,000 texts are kept as vectors, and some 180,000 more, made the same
way from other seeds, were read once. Nothing is read otherwise. These are
refused with a message, where Home Assistant reads them:

- **What libyaml refuses and PyYAML's own, slower loader takes.** Home
  Assistant tries that one second. Texts damaged at random fall into five
  groups by libyaml's message, and the refusal adds that Home Assistant may
  still read the file:

  | Example | libyaml's message |
  |---|---|
  | `{entity_id:[light.a]}`, no space after the colon | found unexpected ':' |
  | A block text whose first line begins with a tab | found a tab character where an indentation space is expected |
  | `[?, 1]` | did not find expected ',' or ']' |
  | `%FOO bar` before the document | found unknown directive name |
  | `"\ud83d"`, half a character | found invalid Unicode character escape code |

  The first is the one a person might write. It is refused because reading
  it means changing the scanner.
- **`!!int` and `!!float` before text that only Python's `int()` and
  `float()` take**, such as `!!int '5 '`.
- What JSON does not hold: dates, whole numbers beyond 64 bits, infinities,
  keys that are not text. Only the entry they are in is left out.

### Faults found by widening the vectors

All in Marge's own code above the parser, and fixed:

- A file that begins with a byte-order mark and has more than one entry was
  refused. The wrapper named the encoding, and libyaml takes the mark off
  only while finding the encoding itself.
- `! 'on'` gave the text `on`. A lone `!` makes libyaml treat quoted text as
  unquoted, so Home Assistant has true.
- A `!` with nothing after it gave null; Home Assistant has empty text.
- A mapping with a value Marge does not hold was refused even if the same
  key was given again later, which is the one that counts.

## If the choice is opened again

- When Miri or a fuzzer finds a memory fault in the parser that cannot be
  mended in the copy, or a target cannot take it and the file cannot be read
  on a host instead.
- When `libyaml-safer` has mended its three crashes. It would remove the
  unsafe code, the wrapper is small, and `tools/yaml-compare` with the
  vectors is the test.
- `saphyr-parser` would need its lost cases above accepted as known
  differences, or changed upstream.
- Seen in the registry and not tried: `rs-libyaml`, `libyaml-rs`,
  `unsafe-libyaml-norway`, `yaml-rust2`.
