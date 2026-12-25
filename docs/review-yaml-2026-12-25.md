# Review: the YAML parser

A review limited to one question: what Marge should do about reading
`automations.yaml`, where the parser in use is unsafe and archived and the
alternatives each failed. Written at commit `b1d088e`. It builds on
`docs/yaml-parsers.md`, which records the four parsers tried; this adds
checks of its own and a recommendation. Nothing here is a decision; it is
input for the owner.

## Recommendation

**Keep `unsafe-libyaml`, stop looking for a replacement, and turn the two
worries about it into things that are checked.** In order:

1. Fix the byte-order-mark fault. It is one line in Marge's wrapper, not a
   fault in the parser.
2. Run the parser under Miri in CI, for a 64-bit and a 32-bit target.
3. Take the parser's source into the repository, unchanged, so that
   "archived" stops mattering.
4. Put the YAML reader behind a feature of `marge-core`, so the core still
   builds with no unsafe code at all.
5. Close the remaining differences as a class, by enumeration.
6. Spend the remaining effort on Marge's own reader above the parser,
   which is where a wrong value is most likely to come from.

## Why keep it

The requirement is not "parse YAML". It is "read the file as Home Assistant
does", and Home Assistant reads it with libyaml. `unsafe-libyaml` is
libyaml's C source translated to Rust by a tool. That makes it the only
candidate whose behaviour is the oracle's by construction.

| Parser | What it costs |
|---|---|
| `unsafe-libyaml` | A risk that has not shown: unsafe code with no upstream |
| `libyaml-safer` | Faults that have shown: it panics on a file with block text and no final newline |
| `saphyr-parser` | Faults that have shown: it refuses files Home Assistant reads, and changes one value silently |
| `serde_yaml_ng` | Cannot work: quoting is lost before Marge sees the value |

Each alternative trades a possible fault for observed ones. I ran
`tools/yaml-compare compare` and its output agrees with the document: 5
texts panic `libyaml-safer`, 24 differ in `saphyr-parser`.

The two worries, taken in turn:

- **Unsafe code.** What matters is who supplies the input. It is the
  owner's own file on the owner's own disk, at most 4 MiB, not something
  from the network. The same logic reads the same file in every Home
  Assistant install. The open question is whether the translation is
  faithful, and that can be tested (below).
- **Archived.** libyaml itself has barely changed in years, and a machine
  translation of it has nothing to keep up with. "Unmaintained" costs
  something only on the day a fault is found. On that day the project
  needs the source in hand, which step 3 gives it.

## What was checked here

### The byte-order-mark fault is in the wrapper

`docs/yaml-parsers.md` says a file that begins with a byte-order mark and
has more than one entry is refused, and Home Assistant reads it.
`crates/marge-core/src/yaml/events.rs:42` calls
`yaml_parser_set_encoding(p, YAML_UTF8_ENCODING)`. With the encoding given,
libyaml skips its own detection, which is the step that removes the mark.
The mark then counts as a column, the first entry sits one column to the
right of the second, and the parse fails.

Tried with `unsafe-libyaml` 0.2.11 in a scratch program, and with PyYAML
6.0.5 from the oracle's environment:

| Text | PyYAML, both loaders | With the call | Without the call |
|---|---|---|---|
| Mark, one list entry | reads | reads | reads |
| Mark, two list entries | reads | **refuses** | reads |
| Mark, then a two-key mapping | reads | **refuses** | reads |
| Mark at the start of the second line | refuses | refuses | refuses |
| No mark | reads | reads | reads |

Removing the call makes all five agree. The text is a Rust `&str`, so it
is always UTF-8 and detection cannot choose anything else. The first three
rows belong in `yaml_vectors.json`, with block text that ends a file
without a newline, as the document already says.

### The parser under Miri

Miri runs Rust and reports undefined behaviour: reads out of bounds, use
after free, unaligned access, leaks. Because `unsafe-libyaml` is Rust with
no C in it, Miri can run all of it.

| Run | Texts | Result |
|---|---|---|
| 64-bit | 700 from `yaml_vectors.json`, 294 damaged by random edits, 6 chosen (the mark, block text with no final newline, a tag before a comma, a cut-off quoted text, 300 open brackets, a self-referring alias); each parsed twice | No undefined behaviour, no leak. 4 min 24 s. |
| 32-bit (`i686`), with Miri's strict alignment check | 246 of the same | No undefined behaviour, no leak. 1 min 18 s. |

The 32-bit run is the one that speaks to the old advisory about unaligned
writes (RUSTSEC-2023-0075) that the document says to read again before any
embedded use. It is a sample, not a proof. It is also the first evidence
about memory safety, as distinct from the absence of crashes.

These runs used the parser directly, as Marge's wrapper calls it. They did
not go through the wrapper itself; the CI job should.

## The steps

### 1. Fix the byte-order mark

Remove the `set_encoding` call, add the vectors, and correct the note in
`docs/yaml-parsers.md`.

### 2. Miri in CI

A job that runs the reader's tests under Miri over a sample of the
vectors and damaged texts, for the host and for one 32-bit target. A
thousand texts took under five minutes. A fixed sample on every push and a
larger one nightly would both be reasonable. A fuzzing target with the
address sanitiser is a further step, and less urgent once Miri runs.

### 3. Take the source in

Copy `unsafe-libyaml` 0.2.11 into the repository unchanged, about 11,900
lines, as a path dependency, with a note of where it came from. Then:

- A fault found later can be fixed in place.
- The `unsafe_code` lint's one exception becomes two named places, and
  nothing else.
- Advisory tools stop reporting the crate as unmaintained. That is honest
  only if the project really has taken it on, so say so in
  `docs/yaml-parsers.md`.

Until then, pin the version exactly. `crates/marge-core/Cargo.toml` asks
for `"0.2.11"`, which allows a later release.

### 4. A feature for the reader

Make `yaml` a feature of `marge-core`, on by default. The check in
`scripts/verify.sh` that builds the core alone could then also build it
without the feature, under `forbid(unsafe_code)`. That proves the rest of
the core needs no unsafe code, and it keeps the plan in `docs/blue-sky.md`
open: on a small device the configuration is read on a host, and the
device never parses YAML.

### 5. The remaining differences, as a class

Four texts are refused that Home Assistant reads through its second
loader, and three more are known from the `saphyr-parser` comparison. They
are one class: **libyaml refuses, PyYAML's own scanner reads.** Today the
class is known by the examples that happened to turn up.

It can be listed. In the oracle's Python environment, read each text with
`CSafeLoader` and with `SafeLoader` and keep those where only the second
succeeds. Run that over the vectors and a few hundred thousand damaged
texts, and group what is found by libyaml's message. Then, for each group,
decide once:

- **Refuse, loudly.** This is within the project's rule: a refusal is
  allowed, a different answer is not. The message should say that Home
  Assistant would have read the file.
- **Or read it**, where the group is something a person would really
  write.

The byte-order mark looked like a member of this class and is not: both of
PyYAML's loaders read it.

### 6. The reader above the parser

The parser yields events. Turning them into values is Marge's own 512
lines in `crates/marge-core/src/yaml.rs`: which unquoted words are
booleans, which are numbers, `10:30` as 630, merge keys, anchors, tags.
None of that comes from libyaml; in Home Assistant it is PyYAML's resolver
and constructor, written in Python. A silently different value is more
likely to come from here than from the parser.

The 13,094 vectors test this layer, and the document says they are mostly
about numbers and unquoted words. Two additions would widen them:

- **Whole automations, not fragments.** Texts shaped like real files, with
  multi-line templates, long descriptions, nested lists, comments and
  anchors together, generated by the same script and read by Home
  Assistant's loader.
- **The damaged texts as vectors.** The comparison tool checks them for
  crashes only. Where Home Assistant's loader reads a damaged text, its
  value is a vector too.

## When to open the choice again

Only on one of these:

- Miri or a fuzzer finds undefined behaviour in the parser.
- A target cannot take it, and reading the file on a host is not possible
  there.
- `libyaml-safer` fixes its three panics. The swap is then cheap: the
  wrapper is 129 lines and `tools/yaml-compare` is the acceptance test.

## Not recommended

- **Catching `libyaml-safer`'s panics.** One of them is on an ordinary
  file, so this would refuse files Home Assistant reads.
- **Linking the C libyaml.** The same unsafe boundary, plus a C toolchain
  for every target.
- **A parser written for Marge.** YAML 1.1's scanner is large and subtle,
  and "as libyaml does" would have to be earned case by case.
- **Parsing in a separate process.** It guards against a risk that the
  input's source already makes small.
