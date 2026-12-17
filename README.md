# Marge

A Home Assistant compatible automation hub, written in Rust.

Marge does not claim compatibility; it measures it. A pinned Home Assistant
release is the oracle. Both systems are driven with identical inputs through
real paths (MQTT discovery, REST, WebSocket), and everything observable is
compared: API responses, bus events, state changes, and the MQTT commands
sent to devices.

## Status

`scripts/verify.sh` prints the current score. Scenarios that fail are
behaviour Marge does not have yet.

## How verification works

```
scenario.yaml --> Home Assistant (pinned) --> golden trace  (oracle record)
scenario.yaml --> Marge                   --> trace --> diff against golden  (oracle verify)
```

- Each run gets a private MQTT broker and a freshly booted target.
- Steps are separated by barriers, not sleeps: a marker is sent through the
  same channels as the step and the harness waits to see it come back.
- Traces are normalised so that only behaviour is compared: timestamps become
  per-entity ranks, context ids become first-appearance tokens.
- Golden traces are recorded once and replayed several times to prove they
  are reproducible, so day-to-day verification needs no Home Assistant and
  takes seconds.
- Marge may differ from Home Assistant only where
  `oracle/approved-differences.yaml` says so. Entries that stop matching fail
  the run, so the list cannot rot.

## Requirements

Rust 1.88+, [uv](https://docs.astral.sh/uv/), and `mosquitto`. Recording new
golden traces additionally downloads Home Assistant into `oracle/.cache/`.

## History

Marge began as a one-sitting demo in early 2026
([jcrigby/marge](https://github.com/jcrigby/marge)). This is a fresh start
built around the verification harness.

## License

MIT
