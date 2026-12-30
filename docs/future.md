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

- A clock set back, and a sun trigger's position of the sun: the harness
  moves the oracle's clock forward only.
- The harness cannot see when Home Assistant has finished reacting, so it
  waits for a short quiet period after each step. A hook reporting that the
  event loop is idle would remove that wait and the guesswork behind it.

Caution: this means patching or instrumenting the oracle, and a patched
Home Assistant is no longer the thing users run. Any such build would have
to be shown to produce the same traces as the stock release on every
existing scenario before its recordings could be trusted.

## Zigbee2MQTT: what real devices need next

Of 533 discovery payloads for implemented domains (sensor, binary_sensor,
switch, light, number, select) in the Zigbee2MQTT corpus, Marge accepts 521.
The refusals, by count:

- 6 lights and 3 switches: the `group` field.
- 3 value templates on the bridge's own entities: `now().strftime(...)` and
  `lower` (twice).

The corpus also holds climate, cover, fan, button, text, update, scene and
siren payloads, none of them implemented. Button (19) and text (13) use
only what Marge already has; climate, cover, fan and update templates use
`{% set %}`, dict literals and `.get(...)`.

## Numbers and selects: what Marge refuses for now

- A temperature number in a unit other than °C or K, which the oracle
  converts to the unit system's, and units spelt with the micro sign,
  which it respells.
- `min`, `max` or `step` other than JSON numbers (the oracle coerces text),
  and select options other than a non-empty list of text.
- A select's `device_class`, which the oracle drops.
- `number.set_value` with a value that is not finite, and readings of
  whole numbers beyond 128 bits.
- A number's command template given a whole value beyond 2^127. Without a
  command template the value is sent exactly, as on the oracle (scenario
  `mqtt_extreme_values`).
- Light counts such as `brightness_scale` beyond 2^63.
- Restoring an optimistic number's or select's value after a restart, which
  the oracle does from its stored state.

## Discovery that Marge refuses for now

Home Assistant accepts each of these. Marge logs the reason and ignores the
payload rather than approximate, so each is a candidate for a later rung:

- Names and `default_entity_id` values holding an HTML entity such as
  `&amp;` or `&#65;`, which Home Assistant's slugify decodes. Marge refuses
  any `&...;` of letters, digits and `#`.
- Names that are not ASCII. Home Assistant transliterates them into entity
  ids (`Küche` becomes `kuche`).
- Templates longer than 4,096 bytes, nested deeper than 32 (a chain of 32
  attributes or sums, or 32 brackets in one another), or
  with more than 8 signs or `not`s in a row. MiniJinja's parser recurses without a
  bound on these, and Zigbee2MQTT's longest template is under 500 bytes.
  At render, any text or list over 1 MiB from `+`, `*`, `join` or `tojson`
  is refused; Python would build it, and Home Assistant would stall or run
  out of memory. So is a render that prints more than 2 MiB in all, twice
  the largest payload: `{{value}}` 455 times over 1 MiB payloads had held
  1.4 GB, and now peaks at 23 MB. A refused render, like any failed
  render, leaves the entity as it was and is not logged, where Home
  Assistant logs a failed render; that is still to do.
- A device with `suggested_area` (the area becomes part of the entity id),
  with `connections`, with several identifiers, or with no name (Home
  Assistant then uses the broker's host name).
- `name: null` on an entity that has no device.
- Any discovery field Marge does not act on, such as `expire_after`,
  `force_update` or `encoding`. Home Assistant ignores fields it does not
  know; Marge cannot tell an unknown field from one it has not implemented.
- Enabling an entity that was announced with `enabled_by_default: false`,
  and removing one (an empty discovery payload).
- Components other than sensor, binary sensor, switch and light. Each
  payload is logged by its discovery id.
- Templates that use anything not yet checked against the oracle. A
  template may only print expressions built from its own variables, plain
  constants (`12`, `2.5`, `'text'`), `.name` and `[constant]` lookups,
  `+ - * /`, `"text" in x`, `a if b else c`, and the filters `int`, `float`,
  `round`, `join`, `tojson`, `default`, `string` and `truncate` with
  constant arguments, comparisons, `and`, `or`, `not`, `~`, the tests
  `defined`, `undefined` and `none`, lists, the filters `lower`, `upper`,
  `trim`, `length`, `count` and `list`, and the methods listed under
  "Automations that Marge refuses for now", inside `{% if %}`, `{% elif %}` and `{% else %}`.
  These follow the oracle's Python and Jinja, checked against the template
  vectors. Everything else is refused at discovery with the reason: other
  statements (`{% set %}`, `{% for %}`), other tests, functions
  (`now()`), lookups by a variable, `//`, `%`, `**`, unary minus, other
  filters (`is_number`, ...), filter keyword arguments, names starting
  with `_`, and literals such as `1e-7` or `007` that Jinja and MiniJinja
  read differently.
- What a template in an automation prints becomes a value as Python reads
  it (`5` a number, `['a', 'b']` a list). Some spellings that Python reads
  and no ordinary template prints end the run with the reason instead:
  numbers such as `0x10` or `1_000` in a list, whole numbers beyond 64
  bits, complex numbers, comments, prefixed or adjoining texts, and
  escapes such as `\u0041`.
- Printing a Python method. Jinja's `x.name` finds a Python attribute
  before a key (`value_json.items` is the dict's method), and `x["name"]`
  falls back to one when the key is missing. The oracle prints the method
  with its memory address; Marge refuses to render the message. A method
  that is only tested, looked into or passed to a filter behaves as on the
  oracle. The numbers' data attributes (`real`, `imag`, `numerator`,
  `denominator`) are implemented.
  Value templates see `value` and `value_json`; the oracle also gives them
  `this`, `entity_id` and `name`. Command templates see `value`,
  `entity_id`, `name` and their colour's channels; the oracle also gives
  them `this`. The list widens as each construct is checked against the
  oracle.
- Sensors with a `device_class` and unit pair not yet observed on the
  oracle. Verified: temperature, distance and pressure in the units listed
  in `unit_rule`, power in W, humidity and battery in % or none, pm25 with
  none.
- `qos` other than 0, 1 or 2, and enum `options` that are empty or not all
  text. The oracle refuses the first; the second is untested.

Two things are approximated and not yet measured:

- Templates run on MiniJinja (pinned to one release, since the rewriting
  uses its unstable parser API), limited to the constructs above and
  written out again so that arithmetic, lookups and the filters follow
  Python. Where Marge cannot follow Python it refuses to render, with a
  message saying so, and the vectors pin how often: integers beyond
  2^127 (Python's have no limit), dividing two integers that are not exact
  as floats (beyond 2^53), and text or lists built by `+` and `*` past
  2^20 items counted in full, where Python would run out of memory.
  Of the 39,300 generated vectors, 44 are refused this way.
- Entity ids are remembered by unique id only while Marge runs. Home
  Assistant keeps them across restarts.

## Light service calls and colour lights not yet covered

Marge refuses these or has not yet checked them against the oracle:

- `color_name` and `profile` in `light.turn_on`. Home Assistant accepts
  both. Marge answers 400 and logs that they are unimplemented. They need
  the CSS colour table and the light profiles file.
- WebSocket error wording. Only the message for an unknown key (`not a
  valid option at 'bogus'`) is recorded. Other validation messages, the
  `not_implemented` answer and the `unknown_error` answer for a call that
  crashes the light are Marge's own wording and have not been checked.
- A colour-temperature state that is not a number on a kelvin-mode light.
  Marge ignores it. Home Assistant stores it, and later reads fail on it.
- The `template` light schema.

## Basic-schema lights: what differs from the oracle

- A failing command template. Like the oracle, Marge sends the messages
  before the failure, writes no state, and answers 400 over REST and
  `service_validation_error` over WebSocket. The message is Marge's own:
  the oracle's quotes the Python exception, which Marge cannot reproduce.
- A colour report with the wrong number of channels (`1,2` on an RGB
  topic) is logged and ignored. The oracle stores it, and writing the
  state then fails until a good report arrives.
- The oracle drops discovery keys that belong to another schema, such as
  `brightness: true` on a basic light. Marge refuses the payload.
- `brightness_scale` and `white_scale` given as text or as a fraction are
  refused; the oracle converts them to whole numbers.

## Automations that Marge refuses for now

`tools/corpus` measures which matter (`docs/coverage.md`). Each is logged
with its place in the file, its name and the reason, and is not loaded,
where the oracle would load it:

- Templates that use what is not yet checked against the oracle. In
  actions (`data`, `target`'s `entity_id`) and conditions they may use
  what MQTT templates may (above), and
  - `trigger`, with all the oracle puts in it for the triggers Marge has
    (`automation_trigger_variable`);
  - `states('x.y')`, `states.domain.name` and its fields, `is_state`,
    `state_attr`, `is_state_attr`, `has_value`, `now()`, `as_timestamp`;
  - the methods `get`, `split`, `lower`, `upper`, `strip`, `startswith`,
    `endswith`, `replace`, `weekday`, `isoweekday`, `strftime` and
    `timestamp`.

  Refused at load, with the reason: `{% set %}`, `{% for %}` and macros,
  `variables:` and `this`, `states` as a whole or by domain, the filter
  `random` and others, comparisons in a chain (`1 < x < 3`), a test of a
  test, a template in a key, in the action's name or as the whole target,
  and one in a trigger. Ordering lists or mappings with `<` is refused when
  rendered.
- `variables:`, of an automation or among its actions, and scripts. How
  the oracle has them is recorded in `gap_automation_variables` and
  `gap_script_calls`: `script.name` waits for the script to end and
  `script.turn_on` does not; a script sees what it is given and nothing
  else of its caller's, `trigger` included; one that fails ends its
  caller's run too.
- `mqtt.publish` with `evaluate_payload` or `message_expiry_interval`. A
  topic whose template prints a list ends the run, as on the oracle; so
  does one that prints `1, 2`, which the oracle would publish to.
- Actions that target by `area_id`, `device_id`, `floor_id` or `label_id`.
  Service calls over REST and WebSocket accept these, as the oracle does on
  an install with none of them, and log that they were ignored.
- Actions calling a service Marge does not have, calling an automation
  service, or with data the service would refuse. The oracle loads these
  and fails when the action runs.
- State conditions whose `state` names a helper such as `input_text.x`: the
  oracle compares with that entity's state.
- State triggers with `attribute` together with `from` or `to`: the oracle
  matches those against attribute values of any type, not text. A bare
  `attribute` trigger is implemented.

## Reloading automations: what is not modelled

`automation.reload` is matched against the oracle in `automation_reload`:
automations matched by id or, without one, by alias and whole
configuration; the unchanged left running; the others removed (with an id
shown as unavailable, as the oracle's entity registry keeps them) and
created again with their on or off and last run; an id's entity id kept
from other automations and given back when the id returns;
`automation_reloaded` in the call's context. Ids are matched as the oracle
matches them (`automation_ids`): of automations sharing an id the first is
loaded and the others are logged and left out, at a start and at a reload;
a reload compares the loaded one with the last configured with its id, so
when those differ it is created again; an id that is not text (`id: 123`)
leaves its automation out, logged. Not modelled:

- `automation.reload` with `id`, which reloads one automation, is refused.
- The automations' registry is written as soon as it changes, at a start
  or a reload, whatever `MARGE_SAVE_STATES` says; the oracle writes its
  registry 10 seconds after the last change, so a kill within those loses
  it there and not here. No scenario kills the oracle that soon after an
  automation is added.
- An automation that cannot be loaded is left out, here as at a start;
  the oracle shows it as an unavailable entity (read in its source, not
  recorded).
- A missing or unusable `automations.yaml` fails the call with 400 and
  leaves the automations as they were; an empty one is no automations
  (`automation_reload_empty_file`). The missing file is recorded in
  `gap_automation_reload_missing_file`: everything matches but the
  message, where the oracle names the line of its `configuration.yaml`
  that includes the file. Marge reads no `configuration.yaml`, so its
  message names only the file; matching it means reading the includes of
  `configuration.yaml`, or an approved difference (the owner's call).
- At a start, the oracle with a missing or unusable `automations.yaml`
  fails to parse `configuration.yaml` and runs in recovery mode, without
  its integrations, so it never connects to MQTT and the harness cannot
  record it (read in its log). On a fresh install the oracle writes an
  empty one first, so it never meets a missing file there. Marge takes a
  missing file at a start as none, with a warning, so that a fresh
  install starts; one that cannot be used stops it with exit status 2
  (`an_unusable_automations_file_stops_marge_and_a_missing_or_empty_one_does_not`
  in `crates/marge/tests/stop.rs`).
- An entry holding a whole number beyond 64 bits, NaN, an infinity or a
  mapping key that is not text is left out with a warning; the rest of
  the file loads. The oracle holds those values, and refuses or accepts
  the automation on what it means.

## Automation runs: what is modelled, and what is not

Runs overlap as on the oracle, where each is a task on one asyncio event
loop. Marge's engine plays the loop's iterations through, one per call to
`Engine::iterate` (`crates/marge-core/src/engine.rs`): when a call's MQTT messages go out, when
an optimistic entity writes what it assumed, and how many iterations later
its run goes on. `mode` (single, restart, queued, parallel), `max` and
`max_exceeded` behave as on the oracle, a failing call ends its run, and
`automation.turn_off` stops runs in flight unless `stop_actions` is false.
Scenarios `automation_modes`, `automation_runs_interleaved` and
`automation_concurrent_runs` (formerly a gap) pin this. Every rule, its
cause and its recording are in `docs/scheduling.md`, and
`scripts/schedule-mutants.py` checks that the recordings hold them.

The engine is in the core and reaches everything outside through a `Host`
trait: states, events, time, ids, logging, and the three round trips to the
MQTT task (`begin`, `resume`, `cancel`), which are its only async methods.
Unit tests drive it with a fake host whose switches behave as optimistic
MQTT switches (`engine::tests`). The shell
(`crates/marge/src/automation.rs`) takes service calls between iterations,
so automations that trigger each other for ever can be turned off; before,
the task never read its mailbox while runs were in flight. One iteration
also takes at most `EVENTS_PER_ITERATION` (1024) events, leaving the rest
for the next, so an automation that triggers itself within an iteration
(on `automation_triggered`, with no actions) cannot keep one going for
ever; the shell yields to the runtime after each iteration.

An automation's own state is an entity like any other: a state trigger on
`automation.x` fires when x is turned on or off and when a run starts or
ends (`current` changes), as recorded in
`automation_state_trigger_on_automation`. On the oracle a state trigger's
callback runs inside the write, so the run it starts takes its first step
before the run whose start wrote; the engine takes the events a start fired
before that run's first step, nesting at most `NESTED_STARTS` (8) deep.
Creating the automations at start triggers nothing, since the oracle
attaches triggers once all exist; one created by a reload does trigger,
as the oracle's code reads (not recorded).

The oracle handles an `automation_triggered` event one loop iteration later; no recorded scenario fires
anywhere near 1024 events in one iteration, so the bound reorders nothing
recorded, but a burst that large would be split where the oracle's is not.

It is not yet a pure step function `(input, now) -> (outputs, next wake)`:
the three round trips are awaited in the middle of a run. Making them
outputs and inputs would mean rewriting every nested call (an event
starts a run, which begins a call, within an iteration) as explicit
continuations; once the MQTT platform is in the core too, those calls are
plain function calls and that rewrite is not needed. Iterations are still
counted, and timers ring at the start of an iteration: delays and `for:`
have wake times on the host's monotonic clock (see "Time and ids").

Not pinned, or approximated:
- A restarting run may wait 8 iterations or 9 for the runs it stops, and a
  queued one 0 or 1, for all the recordings show (`docs/scheduling.md`).
- A restart with a run in flight is recorded only for a run waiting out
  a delay (`restart_delay_pending`): it is not resumed. A run held
  between the messages of a call at a stop is not recorded.
- A basic light whose command sends several messages sets all of its
  brightness, colour and effect when the first goes out; the oracle sets
  each as its own message goes out. A command that sets one of those to
  what it already was is taken as leaving it alone.
- A call reaching several entities is gathered, starting a loop iteration
  late, by the count of named available entities; the oracle counts the
  entities its service matched, which can differ for unusual targets.
- An entity announced again or removed while a call to it is in flight
  takes nothing from that call. No scenario can reach this: each step
  settles before the next.
- `wait_template` is refused, as it is rendered again whenever something it
  reads changes; `wait_for_trigger` (recorded in
  `automation_wait_for_trigger`) and `delay` are
  implemented (see "Time and ids"). `delay: "1:99:99"` loads as 1 hour,
  99 minutes and 99 seconds, as the oracle's parser reads it (read in its
  source, not recorded).
- `max: 1` and other values the oracle rejects: the oracle shows such an
  automation as unavailable; Marge leaves it out, as it does every
  automation it refuses. Text and fractions, which the oracle coerces, are
  refused.

## Runtime robustness: what remains

From the review of 2026-12-18. Done: a stopped core task fails calls and
ends the process; slow WebSocket clients are disconnected; automations read
a feed that never drops events; MQTT commands go out in discovery order;
while the broker is down entities are unavailable and take no commands, as
on the oracle (scenario `mqtt_broker_outage`).

Also done:
- No accepted input may panic. Property tests in
  `crates/marge-core/src/mqtt/robustness_tests.rs` drive vetted templates,
  accepted discovery payloads, messages and validated service calls with
  values at the edges of every number type, and fail on any panic. They
  found a third reachable panic (`truncate` overflowing), and catch both
  that the review of 2026-12-18 reproduced (`round(70000)`, and
  `number.set_value` beyond 64 bits).
- The token is compared in constant time, and an empty one is refused at start.
- The WebSocket API takes the oracle's limits: 10 seconds and 64 KiB for the
  auth message, and 4 MiB for any message. A client that breaks them, or
  sends anything but JSON text to authenticate, is dropped without a reply,
  as on the oracle.
- A panic while the state lock is held stops the process rather than serving
  state that may be half written.
- The MQTT client id is random per run unless `MARGE_MQTT_CLIENT_ID` is set.
  The broker login, TLS (a CA file, and a client certificate and key) and a
  last will of "offline" on `homeassistant/status` are as on the oracle.
  The oracle's "auto" CA (the certifi bundle) and its `tls_insecure` switch
  are not offered: a CA file is required for TLS, and certificate names are
  always checked. The settings, and TLS files down to whether the key fits
  the certificate, are checked at start; the last will is recorded in
  `restart_killed`. TLS and the login are checked by hand against
  mosquitto; the harness broker has neither.
  Reconnection waits 1, 2, 4 and 8 seconds, then every 10 (the oracle always
  waits 10).
- A discovery message that is ignored is logged once for each payload; the
  same one sent again, as a retained one is at every reconnect, is logged
  at debug level. Checked by hand against mosquitto, restarted twice.
- TLS files are read once, at start: a renewed certificate needs a
  restart.
- A command the MQTT client's queue (65,536 requests) has no room for is
  not sent, and its call fails with that reason; it was logged and the
  call answered success. A WebSocket connection may hold 256
  subscriptions; the oracle has no bound. `Settings`, which holds the MQTT
  password, prints without it. An empty `MARGE_CONFIG_DIR` is unset, as
  other empty settings are; it put storage in `./.storage`.
- The task mailboxes are bounded at 1024 and senders wait. While the MQTT
  platform's mailbox is full, the network task stops reading from the broker,
  so a flood is held back by TCP, not Marge's memory. The automation feed
  cannot wait, because events are fired under the state lock, so past 65,536
  unread events Marge stops instead of dropping one. It saves first, as for
  a dead core task: `fire` raises a signal, since nothing can be saved
  under the lock, and a task in `main` saves and exits 1 (process test
  `falling_too_far_behind_saves_and_exits_1`, two automations on
  `automation_triggered`, which stops in about 2 seconds).
- A stop has one deadline, 10 seconds from the first signal. Past it, or on
  a second signal, Marge does what a dead core task makes it do: it writes
  the states, and the entity registry as the MQTT task last prepared it,
  on a blocking thread that waits on no mailbox, gives that 3 seconds, and
  exits 1. The registry is prepared at most once a second, not at each
  change (which cost 5 MB and 40% more discovery time with 500 entities),
  so a forced stop can miss the last second of changes; a dead core task
  now saves it too. States are also saved before the HTTP drain, the
  step that may be cut short. A failed final save exits 1. SIGHUP stops
  Marge as SIGTERM does (the oracle restarts on SIGHUP). A storage
  directory another Marge holds exits 1, which systemd retries.
  `crates/marge/tests/stop.rs` runs the binary: a clean stop, SIGHUP, a
  reload stuck on a FIFO stopped by the deadline and by a second signal,
  and a held storage lock. The registry half was checked by hand against
  mosquitto. Not done: a stop while setup is still reading files (a signal
  then is counted but the read is not interrupted); WebSocket close frames
  at a stop; HTTP requests that outlive the drain may write states after
  the final save.

- A command issued in the moment between the connection dying and Marge
  noticing can still be queued in the MQTT client and sent after the
  reconnect. The oracle would fail it.
- The order of commands for a call naming several entities is discovery
  order in Marge. The oracle's order is not checked: the harness sorts MQTT
  messages within a step by topic.
- Process exit on a dead core task is not exercised by any test, since no
  task can yet be made to fail on demand.
- The MQTT platform's subscribe calls wait while the client's request queue
  is full, and the network task waits while the platform's mailbox is full.
  The queue holds 65,536 requests so this cycle cannot close in practice,
  but nothing proves it.
- Subscriptions are made at QoS 0 whatever the entity's `qos`.
- The core no longer prints, so a basic light's colour message with the
  wrong number of values is dropped without a word, where the oracle logs
  it. Structured logging, still open from the review, should carry it back
  out as a returned outcome rather than a print in the core.

## Time and ids: what is injected, and what is not yet

Done: `marge-core` reads no clock and no random source. The binary
gives the hub a `Clock` (wall time and a monotonic reading) and a seeded
`ContextIds`. Every timestamp, context id, automation `run_id`, the MQTT
client id and the 5-second "recent context" windows come from those.
`scripts/verify.sh` builds the core alone, without chrono's clock or ulid's
random source, and runs clippy with `crates/marge-core/clippy.toml`
refusing std's clock and print calls. The test
`the_same_clock_and_seed_give_the_same_run` shows a hub replays exactly.

Delays (`automation_delay`, `automation_delay_reload`,
`restart_delay_pending`): the engine keeps the delays being waited out in
a timer heap on the host's monotonic clock, rings those due at the start
of each iteration, and tells its task when the next one ends
(`next_due`); the task sleeps until then. The harness moves both
targets' clocks forward with `advance` (README), through the oracle's
test-only `oracle_clock` integration and Marge's `MARGE_TEST_CLOCK`,
both loaded only into scenarios with an `advance` step (the owner's
choice after the review at c1ba6bf), so the others run an untouched
oracle.
Moving Marge's clock wakes its automation task
(`moving_the_test_clock_rings_the_timers_it_passes`), so a timer the move
passes rings without waiting for another event. A delay with a template, a sign, an exponent
or numbers as text in its mapping is refused at load.

`for:` on state triggers (`automation_state_for`,
`automation_state_for_reload`): a matching change sets a timer on the
same heap, with what the entity must keep showing, or, with `from`
alone, must stay away from. A later change to the entity that breaks
that cancels the wait, its removal included; turning the automation off
or a reload that replaces it drops its waits, and one left unchanged
keeps them. When the period has passed the conditions are read, and the
automation starts in the context of the change that began the wait.
Without `from` or `to` every change, an attribute's included, sets a
wait beside those already running, as on the oracle.

Time triggers (`automation_time`, `automation_time_reload`): each time of
day is a timer on the same heap, set when the automation is loaded or
turned on, dropped when it is turned off or replaced, and set for the next
day as it rings. A time that passed while the automation was off is not
made up for. When the clock jumps past a time several times over, the
automation starts once, and `weekday` and the conditions are read then,
not for the time that passed. A run started by a time has a context with
no parent. The timer waits by the monotonic clock, as the oracle's does,
and is set again if the wall clock shows an earlier time when it rings
(read in its source, not recorded).

A wall clock set forward is a difference from the oracle, on purpose. Read
in its source, the oracle's timer rings late by as much as the clock moved,
which on a board without a battery clock is hours after a start. Marge
compares the two clocks at least once a minute while a timer waits, and
sets the timers again. A time the clock was set past starts its automation
if the clock moved by three hours or less, and is left for the next day if
by more, as cron does. No scenario can show it: the harness moves both
clocks together, and so does `advance` on Marge.

Times of day are in the home's time zone (`MARGE_TIME_ZONE`), and so is
the weekday (`automation_time_zone`). A time in the hour the clocks skip in
spring does not come that day; one in the hour they repeat in autumn comes
twice. The zones are built into Marge (jiff-tzdb) and change with its
releases; the oracle takes them from the system it runs on. The zone can
be changed only by starting Marge again, not from the API. The MQTT
sensor's timestamps and the API's are in UTC whatever the zone, as on the
oracle.

Not yet:
- A time trigger's `at` naming an `input_datetime` or a timestamp sensor,
  with or without `offset`, or holding a template: refused at load.
- The oracle starts a time trigger 50 to 500 ms after the second, at
  random, so automations with the same time start in no fixed order there.
  Marge starts them on the second, in the order they were loaded.
- `wait_template`, which has to be rendered again whenever something it
  reads changes.
- A `wait_for_trigger` with an empty list of triggers, and one with
  `enabled` or `alias`, are refused. A template that reads the `wait`
  variable is refused too.
- An automation cannot call `automation.*` services
  (`gap_automation_calls_automation`).
- Across a restart (recorded in `restart_timers`) a pending delay is
  dropped, a time of day that passed while stopped is not made up for, and
  a `for:` begins again when its entity comes back in the state it had.
- That each timer falls at least ten seconds beyond an `advance` that
  should not reach it is up to the scenario's author. The harness checks
  the other half: it refuses a run whose steps took ten seconds of real
  time or more by the last `advance` (`REAL_MARGIN`).
- Other timers still run on tokio: the flush and snapshot intervals, MQTT
  reconnection waits, the registry flush and the WebSocket auth timeout.
  They do not follow the test clock.
- After a restart the oracle's wall clock is ahead only from the test
  integration's setup on, so what its core does before that is stamped with
  the real time.
- The seed is not logged or settable, so a live run cannot yet be replayed;
  only tests use a fixed seed.
- Context ids are ULIDs from a SplitMix64 stream rather than from a
  cryptographic source. They are unique within a run and are not secrets,
  but they are guessable from one another, which Home Assistant's are not.

## Reading automations.yaml

`crates/marge-core/src/yaml.rs` reads YAML as the oracle's loader does:
with libyaml for the grammar, and YAML 1.1 for what unquoted text means
(`on` is true, `10:30` is 630). About 20,000 texts read by the oracle's own
loader are checked (`oracle/src/oracle/yaml_vectors.py`), and
`automation_yaml` shows it in a running automation. The wrapper around
libyaml (`yaml/events.rs`) is the only unsafe code in Marge's own source.

- When libyaml refuses a file the oracle tries again with a second loader,
  written in Python, which accepts a little more. Marge refuses the file,
  saying where. The five groups there are, the likeliest to be written being
  `{entity_id:[light.a]}`, are in `docs/yaml-parsers.md`.
- Dates, whole numbers beyond 64 bits, NaN, infinities, keys that are not
  text, `!secret`, `!include`, `!env_var` and `!input` each leave out the
  automation they are in.
- The oracle warns of a key given twice in a mapping; Marge takes the last,
  as the oracle does, and says nothing.
- The parser is archived upstream and carried in `vendor/`. The others
  tried, and how each failed, are in `docs/yaml-parsers.md`.
- `automations.yaml` may be 4 MiB at most, as reading takes some twenty
  times that in memory; the oracle has no limit.
- Nesting beyond 128 levels, and files that come to more than a million
  values with their aliases written out, are refused; the oracle has no
  such limits.

## Entity domains: how one is added, and what is not pinned down

Each MQTT domain is one type implementing `Platform`
(`crates/marge-core/src/mqtt/platform.rs`): its `Meta` (domain name,
default name, device classes, reserved attributes, whether it takes
commands), how it reads its payload, its topics and templates, how it reads
a message, what it shows, and how it carries out a `Call`. The type holds
the domain's configuration and its state together, so a domain with several
values (a cover's position and tilt, a climate's modes and temperatures)
keeps them in its own fields rather than in a value shared by all domains.
`MqttEntity` keeps only what every domain has: names, availability, the
device's JSON attributes. Adding cover, climate or fan means a new type, a
`Kind` variant, a `Domain` variant, one line in each of the `by_kind!`,
`each!` and `assumed_parts!` macros and in `Domain::kind`, `Domain::parse`
and `Domain::carry_over`, and new `Call` variants for its services.

What an optimistic command may assume is the domain's own type too,
`Platform::Assumed`: `Option<String>` for on or off or a value, on or off
with a `LightState` for a light, `()` for a sensor. A cover would assume
its state, position and tilt in one type of its own. The domain also says
when each part is taken on (`Platform::assume`): by default all of it once
the command's messages are out; a basic light takes brightness and colour
as the first goes out. `a_call_between_anothers_messages_keeps_its_brightness`
pins that down; no scenario interleaves two calls to one light.

Two things the refactor kept as they were, which no scenario pins down
(a mutation of either passes every test and scenario):

- A sensor whose last reading was unusable stays unwritable after its
  discovery payload is re-sent, until a usable reading arrives. Whether the
  oracle writes a state on rediscovery in that case has not been recorded.
- The order of subscriptions: state topic, availability, JSON attributes,
  then a basic light's other topics. If retained messages on several of an
  entity's topics arrive in subscription order, this order is observable;
  no scenario has retained messages on more than one of them.

## Persistence and restarts: what is not modelled

Done: the entity registry (unique id to entity id, disabled flag, the
attributes an unavailable entity shows), removed entities' ids, restored
states for optimistic switches, lights, numbers and selects, automations'
on/off and `last_triggered`, and `offline` on the birth topic at shutdown.
Scenarios: `restart_mqtt_entities`, `restart_registry_restored`,
`restart_automations`, `restart_lights_off`, `restart_deleted_entity_id`,
`restart_killed` (SIGKILL: the last will, and only what was saved comes
back) and `restart_broker_down` (started while the broker is down).
The property `a_restored_entity_shows_what_it_showed` checks each domain's
restore.

What differs, or is not checked:
- By default Marge saves as Home Assistant does: states every 15 minutes,
  the registry once it has gone 10 seconds without changing, and both at a
  stop. `restart_killed` kills both hubs soon after discovery, when neither
  has written the registry, and again after a wait, when both have. A
  registry that keeps changing is never written until it stops, on the
  oracle too: its store moves a pending write to 10 seconds after each
  change (read in `homeassistant/helpers/storage.py`). The
  oracle writes the registry 180 seconds after a change while it is still
  starting; Marge has no such phase and always waits 10.
  `MARGE_SAVE_STATES=on-change` saves states within 2 seconds and the
  registry within 1; it is not compared with the oracle, and a SIGKILL
  smoke test showed it doing what it says.
- A failing write is only logged. Nothing reports it through the API, so a
  full disk leaves Marge reporting RUNNING while nothing is kept.
- Automations have no entity registry: an automation's entity id comes
  from its alias each start, as before.
- A removed entity's id is kept for ever. Home Assistant forgets removed
  entities after 30 days. A removed entity's disabled flag is not kept.
- There is no device registry. A device's name is held per entity, in
  the attributes the registry keeps.
- A number that was unavailable at shutdown: Home Assistant restores its
  last native value, while Marge restores nothing. Not recorded.
- Sensors and binary sensors restore only with `expire_after`, which Marge
  refuses at load time.
- Restored states older than 7 days are dropped, as on the oracle. Nothing
  runs long enough to check this.
- Removing a disabled entity by an empty discovery payload is still not
  implemented.

