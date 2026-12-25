# Sources taken in

## unsafe-libyaml

libyaml's C source translated to Rust by a tool, with which Marge reads
`automations.yaml`. Its author archived the project in March 2024, so Marge
carries it from here: a fault found is fixed in this copy. Why this parser:
`docs/yaml-parsers.md` and `docs/review-yaml-2026-12-25.md`.

- Version 0.2.11 as published on crates.io, MIT licence. The published archive's SHA-256 is
  `673aac59facbab8a9007c7f6108d11f63b603f7cabff99fabf650fea5c32b861`.
- Changes since, each with its reason:
  - `Cargo.toml`: warnings are off, as Cargo has them for a published crate.
  - The code: none. Give each change a test.
- `SHA256SUMS` holds every file as it is here; `scripts/verify.sh` checks it.
- `scripts/miri.sh` checks it for memory errors, through Marge's reader.
