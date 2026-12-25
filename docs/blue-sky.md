# Blue sky

Far-off ideas that nobody is building soon, kept here because they should
shape architecture now. Nearer ideas and known gaps against the oracle live
in `future.md`. Nothing here is planned or scheduled.

## Marge on FreeRTOS or bare metal

Owner's note (2026-12-18): a stretch goal down the road is getting this
lighter implementation working on FreeRTOS or bare metal.

Statements below about what individual crates support are from memory and
have not been checked.

### First decide what it talks to

Zigbee2MQTT and an MQTT broker both need a Linux box today. A bare-metal
Marge that is only an MQTT client still depends on that box, so the goal
needs a deployment story before anything else:

- **Client to an external broker.** The least work, and the harness can
  drive a real board over the network almost unchanged. It proves the port
  but removes no hardware from the home.
- **Embedded broker on the device.** This serves Wi-Fi MQTT devices
  (Tasmota, ESPHome over MQTT) with no Linux box. It is the first version
  that stands alone.
- **On-chip radio (Zigbee, Thread or Matter).** A very large scope, better
  treated as a separate project.

### The one move worth making now

Today `marge-core` holds the logic, while the hub, service dispatch and
automation runner live in the binary as tokio tasks, channels and a mutex.
That half will not port.

Move it into the core as a single step function: an input (MQTT message,
API call, timer expiry) and the current time go in, and outputs (state
events, MQTT publishes, "wake me at T") come out. Clock, entropy, storage
and transport become ports. The Linux binary and an embedded binary are then
two thin shells around the same core.

This is worth doing regardless of the stretch goal:

- It fixes three findings in `review-2026-12-18.md`: automations run inline
  on one task, lagging consumers lose events silently, and multi-entity
  commands publish in a nondeterministic order.
- It gives Marge virtual time, which delays, `for:` and time triggers will
  need.
- It lets the oracle's verdict carry to every port, since the proven logic
  is the same code.

### Constraints to adopt now

- **Bytes per entity as a budget.** `perf-history.md` shows 6.4 MB idle and
  13.2 MB with 500 sensors, roughly 13 KB per entity. On a microcontroller
  that figure is the limit, not the 12 MB total. Likely contributors are
  `serde_json` maps for attributes, retained discovery configs, and a
  template environment built per template.
- **Bounded queues with defined overflow.** Both mailboxes are unbounded
  today. Refusing discovery when full fits the existing loud-rejection rule.
- **Templates as a verified subset.** MiniJinja is probably std-only and is
  large. The load-time allowlist recommended for correctness is also what
  makes a small evaluator, or host-side precompilation, possible.
- **Config compiled on the host.** Parse and validate YAML on a PC and ship
  a compact validated artifact, so the device carries no YAML parser and the
  loud rejection happens before anything is flashed. The YAML reader
  (`crates/marge-core/src/yaml.rs`, on libyaml) does no I/O and is apart
  from the engine, so it can be the host's half.
- **Float maths checked on target.** The colour maths is bit for bit against
  Python on x86. A different `libm` or soft-float may differ in the last
  bit, so the colour vectors need to run on the target.
- **Binary size as a budget.** Flash is as scarce as memory there, and
  nothing measures the release binary today.

### Rungs

1. **Sans-I/O core** with an injected clock and injected context ids, plus
   the new budgets. `Context::new` currently reads the clock and a random
   source inside `marge-core`.
2. **Constrained Linux profile in CI.** A single-threaded runtime under a
   hard memory cap, as a cheap proxy for a small target.
3. **ESP32-S3 with PSRAM under ESP-IDF.** That is FreeRTOS with Rust `std`
   available, so most of the code carries over. The harness targets the
   board by address, with heap high-water from a debug endpoint in place of
   `/proc`.
4. **`no_std` plus `alloc` on Embassy** for true bare metal. Keep `alloc`
   with caps: Home Assistant's model of strings and free-form attributes is
   too dynamic for fixed-capacity containers.

The full REST and WebSocket API may not belong on rung 4. A reduced profile
can be verified by diffing its traces against host Marge, which the oracle
has already judged.

### What not to do yet

- Do not make `marge-core` `no_std` now. A compile-only check against a
  bare-metal target is a cheap later guard against std creep, once the
  dependencies allow it.
- Do not pick the embedded template engine before the template strategy for
  correctness is settled; they are the same decision.

### Naming

"Blue sky" is the label for this file, not for a product: Bluesky is a
well-known social network. If the embedded variant needs its own name,
something tied to Marge would serve better.
