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
