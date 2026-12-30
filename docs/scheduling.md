# The order automations run in

On Home Assistant every automation run is a task on one asyncio event loop.
When several runs use the same switch, what it ends up as depends on which
of them goes first, and that on how many turns of the loop each step takes.
Marge plays those turns through (`Engine::iterate` in
`crates/marge-core/src/engine.rs`). This page has every rule, what in Home
Assistant 2026.12 causes it, and the recording that holds it.

`scripts/schedule-mutants.py` breaks each rule in turn and replays the
recordings, so the last column is checked, not claimed. **After moving to
another Home Assistant release**: record again, and if one of these
scenarios differs, this table says which cause to look at.

Something that happens between two iterations, such as an event sent over
REST or a timer ringing, counts as happening in the iteration before the
one Marge plays next.

| | Rule | Cause in Home Assistant | Held by |
|---|---|---|---|
| 1 | A run starts in the iteration its trigger fires in, and goes on until it has to wait | `async_run` is an eager task | `automation_runs_interleaved` |
| 2 | An MQTT message handed over is written at the end of the next iteration, after the work queued | The socket is watched with `add_writer`, and the loop looks at sockets once an iteration | `automation_restart_wait`, `automation_runs_interleaved` |
| 3 | The call goes on in the iteration after that: another message, or it writes the state it assumed | The publish waits on a future that the writing sets | the same |
| 4 | The run goes on two iterations after its call ended | The call is a task of its own, which the run awaits (`_async_run_long_action`) | the same; after `mqtt.publish`, `automation_publish` |
| 5 | When the call reached several entities: they start an iteration late, and the run goes on four after | `asyncio.gather` makes a task of each | the same |
| 6 | A call that sends nothing does not make its run wait | Eager tasks that never suspend finish at once | the same |
| 7 | A run goes on two iterations after its delay, its wait or its wait's timeout ended | `asyncio.wait` hears of the future in one iteration and wakes the run in the next | `automation_wake_order` |
| 8 | A wait ended by a state another run wrote goes on before that run | Triggers are called inside the write, before the writer's own task ends | `automation_wake_order` |
| 9 | A wait does not hear what its own run did before it, nor the event that began it | Its triggers are attached only when the wait begins | `automation_wait_own_call`, `automation_wait_for_trigger` |
| 10 | What starting a run fires reaches the triggers before the run's first action | `started_action` and `_changed` come before `run.async_run` | `automation_state_trigger_on_automation` |
| 11 | A queued run goes on the iteration after the one before it ends | `asyncio.Lock` wakes its next waiter | `automation_runs_interleaved`, within one |
| 12 | A restarting run goes on, and announces itself, nine iterations after it began (`RESTART_WAIT`) | The stop signal, the stopped run's wait, the cancelling of its call, its end, and three futures in turn (`Script.async_stop`) | `automation_restart_wait`, `automation_runs_interleaved`, within one |
| 13 | Entering a branch (`if`, `choose`) takes no iteration; exiting one that suspended wakes the parent in the next iteration | Each branch runs in an eager child task (`_async_run_script`); `await` yields only when the task suspended | `automation_branching` |

"Within one": one iteration later gives the same trace in every recording,
because steps fall on alternate iterations there. The number used is the
one counted in Home Assistant's source; two later, or one sooner for the
restart, is caught.

Two limits are Marge's own and change no order in any recording:
`NESTED_STARTS` (8), how deep automations may start each other within one
iteration, and `EVENTS_PER_ITERATION` (1024). They keep automations that
trigger each other for ever from blocking the engine.

## What the check found

On its first run, on 25 December 2026, no recording held rules 7, 8 and
half of 9. A scenario made to hold them (`automation_wake_order`) showed
that 7 and 8 were wrong: a run went on one iteration late after a delay or
a wait, and after the run that ended its wait rather than before. With
other runs on the same switch at the same moment, it could end up on where
Home Assistant leaves it off. Rule 7 had been read in the source and not
recorded.
