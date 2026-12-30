---
name: adversarial-review
description: >-
  Run a fresh-context adversarial review of Marge after a milestone or set of
  commits. Use in a clean subagent with no coding-session history to fuzz new
  surfaces against a live broker, check CI and oracle-drift, verify guardrails,
  and report defects or owner decisions without modifying production code.
---

# Adversarial Review

Run this review from a **fresh context** (a newly invoked subagent or worker)
so you have no sunk-cost bias from writing the code. Do **not** silently fix
bugs during the review; reproduce, document, and report them clearly.

## Checklist

### 1. Verification & CI ground truth
1. Inspect the commits under review (`git log --stat <base>..HEAD`) and confirm
   no guarded verification-layer files (`oracle/golden/`,
   `oracle/approved-differences.yaml`, `oracle/out-of-scope.yaml`,
   `oracle/budgets.yaml`, `oracle/HA_VERSION`, `oracle/src/`,
   `crates/marge-core/tests/data/`, `crates/marge-core/clippy.toml`,
   `scripts/verify.sh`, `.github/`, `.claude/hooks/`, `.agents/hooks/`) were
   changed improperly.
2. Run `scripts/verify.sh` and record:
   - exit status
   - matching scenarios vs recorded gaps
   - harness self-test count
3. Check GitHub Actions on `main` and the latest nightly `oracle-drift` run:
   ```bash
   gh api "repos/jcrigby/marge2/actions/runs?branch=main&per_page=8" \
     --jq '.workflow_runs[] | [.name, .event, .status, .conclusion, .head_sha[0:7], .created_at] | @tsv'
   ```
4. Conditional checks based on touched files:
   - `crates/marge-core/src/engine.rs` touched -> run `scripts/schedule-mutants.py`.
   - `crates/marge-core/src/yaml/events.rs` or `vendor/` touched -> run `scripts/miri.sh`.
   - Hot message/state/template path touched -> check `docs/perf-history.md` and
     run `scripts/perf-pair.sh` if a regression is suspected.

### 2. Black-box adversarial probing
Start a private `mosquitto` broker and a locally built `marge` binary in a
temporary directory and actively try to **crash, hang, OOM, or get wrong
answers** from the newly added or modified features:
- **Resource & amplification bombs**: oversized payloads, repeated string/list
  multiplication, deep nesting, high-rate self-triggering MQTT/automation loops.
  Check peak RSS and confirm Marge stays responsive (e.g., turning off a
  runaway automation succeeds promptly).
- **Boundary & malformed inputs**: `NaN`, `Infinity`, integers > 64-bit /
  > 128-bit, NUL bytes, MQTT wildcards (`+`, `#`) in templated publish topics,
  non-ASCII / HTML-entity names, missing or unreadable files, empty files.
- **Lifecycle & hangs**: reload against an unreadable/blocking file, clean stop
  (`SIGTERM`) and forced stop (second signal / deadline), broker outage during
  in-flight actions.
- **Loud-rejection rule**: try unimplemented options/constructs in the touched
  feature area and verify Marge refuses them loudly at load time rather than
  silently ignoring or approximating them.

### 3. Coverage & architectural sanity
- Check whether the change actually moved the relevant metric (scenario count,
  Z2M corpus acceptance, or `docs/coverage.md` automation load count).
- Flag any architectural debt or owner decisions that should be settled before
  the next milestone.

## Output format

Report concisely with:
1. **Verdict**: Pass / Needs fixes, with commit SHA and exact `verify.sh` + CI numbers.
2. **Probes run**: Table of adversarial cases tried and observed outcomes.
3. **Defects**: Severity (`High` / `Medium` / `Low`), minimal reproducer, and expected HA/Marge behaviour.
4. **Owner decisions & next-milestone advice**: Only items that genuinely need an owner call or architectural prep before building the next phase.
