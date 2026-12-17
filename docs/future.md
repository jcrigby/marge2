# Future ideas

Notes for later. Nothing here is planned or scheduled.

## oracle2: a modified Home Assistant for like-for-like resource comparison

Owner's note (2026-12-17): an "oracle2" that is a changed Home Assistant,
configurable so that it can be compared like for like with Marge. It is for
resource usage only.

Why: the speed and memory comparison currently pits a feature-complete Home
Assistant against a work-in-progress Marge. Stock Home Assistant loads well
over a hundred components regardless of `configuration.yaml`, and the
harness cannot turn them off from outside. A build where subsystems can be
switched off to match what Marge implements would make the resource figures
comparable.

Scope: resource measurement only. The stock pinned release remains the only
authority on behaviour; oracle2 never produces golden traces.

## Compare against a realistic Home Assistant install

The current oracle leaves out the recorder (history database) and the
frontend, so it is lighter than what people actually run. A second resource
baseline with those switched on would show how Marge compares with a real
install, once Marge has history and serves a UI of its own.

This needs no modified Home Assistant: both are ordinary components that
can be enabled in the oracle's configuration.

## Reach behaviour the stock oracle cannot be driven to deterministically

Some behaviour is hard to record reproducibly from an unmodified Home
Assistant:

- Time and sun triggers depend on the wall clock. A controllable clock
  would let a scenario say "it is now 05:30" and record what fires.
- The harness cannot see when Home Assistant has finished reacting, so it
  waits for a short quiet period after each step. A hook reporting that the
  event loop is idle would remove that wait and the guesswork behind it.

Caution: this means patching or instrumenting the oracle, and a patched
Home Assistant is no longer the thing users run. Any such build would have
to be shown to produce the same traces as the stock release on every
existing scenario before its recordings could be trusted.
