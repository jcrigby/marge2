@[CLAUDE.md](CLAUDE.md)

## Antigravity workflow

- **Model & subagent split**:
  - Keep architectural decisions, tricky Home Assistant semantics, and Rust core design in the primary planner session.
  - Delegate read-heavy lookups (Home Assistant Python source in `oracle/.cache/`, CI run logs, corpus failure triage) and mechanical implementations (once an oracle golden trace pins the contract) to `flash` / `research` subagents.
- **Fresh-context adversarial review**:
  - At the end of each feature milestone, invoke a fresh-context subagent following [`.agents/skills/adversarial-review/SKILL.md`](.agents/skills/adversarial-review/SKILL.md) so the review runs with zero sunk-cost bias from the coding session.
- **Verification layer guard**:
  - `.agents/hooks.json` runs `.agents/hooks/guard-oracle.py` before edits or shell commands that touch the verification layer (mirroring `.claude/hooks/guard-oracle.py`). Never bypass it.
