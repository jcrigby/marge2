# Future ideas

Notes for later. Nothing here is planned or scheduled.

## oracle2: a modified Home Assistant as a second oracle

Owner's note (2026-12-17): an "oracle2" that is a changed Home Assistant
which is, among other possibilities, configurable.

Context: it came up right after observing that the speed and memory
comparison pits a feature-complete Home Assistant against a
work-in-progress Marge.

Possible uses (interpretation, not yet confirmed with the owner):

- Switch off Home Assistant subsystems Marge does not have yet, so resource
  comparisons are like for like. Stock Home Assistant loads well over a
  hundred components regardless of `configuration.yaml`, and the harness
  cannot turn them off from outside.
- Switch on things the current oracle leaves out (recorder, frontend) to
  compare against a realistic install.
- Expose internals the stock API hides, for example a deterministic clock
  for time and sun triggers, or a hook that reports when the event loop is
  idle so barriers need no quiet period.

Constraint to keep in mind: a patched Home Assistant is no longer the thing
users run. The stock pinned release should stay the authority on behaviour;
oracle2 would be for fairness of measurement and for reaching behaviour the
stock build cannot be driven to deterministically.
