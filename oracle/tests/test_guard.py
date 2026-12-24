"""The guard hook asks before changes to the verification layer, and only then."""
import json
import subprocess
import sys
from pathlib import Path

import pytest

HOOK = Path(__file__).resolve().parents[2] / ".claude" / "hooks" / "guard-oracle.py"


def asks(tool: str, **tool_input) -> bool:
    out = subprocess.run([sys.executable, "-I", str(HOOK)], input=json.dumps({"tool_name": tool, "tool_input": tool_input}),
                         capture_output=True, text=True, check=True).stdout
    return bool(out) and json.loads(out)["hookSpecificOutput"]["permissionDecision"] == "ask"


@pytest.mark.parametrize("path", [
    "oracle/golden/x.json", "oracle/approved-differences.yaml", "oracle/HA_VERSION", "oracle/src/oracle/driver.py",
    "crates/marge-core/tests/data/z2m_discovery.json", "crates/marge-core/clippy.toml", "scripts/verify.sh",
    ".github/workflows/verify.yml", ".claude/hooks/guard-oracle.py", ".claude/settings.json",
])
def test_edits_to_the_verification_layer_ask(path):
    assert asks("Edit", file_path=f"/repo/{path}")
    assert asks("Write", file_path=f"/repo/{path}")


def test_edits_elsewhere_do_not_ask():
    assert not asks("Edit", file_path="/repo/crates/marge-core/src/template.rs")
    assert not asks("Write", file_path="/repo/oracle/scenarios/new.yaml")


@pytest.mark.parametrize("command", [
    "sed -i s/a/b/ oracle/src/oracle/driver.py",
    "echo x > oracle/golden/a.json",
    "python3 - <<'EOF'\nopen('crates/marge-core/tests/data/x.json', 'w')\nEOF",
    "git checkout main -- scripts/verify.sh",
    "cp /tmp/x .claude/settings.json",
    "mv oracle/golden/a.json /tmp/",
    "rm -rf oracle/golden",
    "cat x >> oracle/budgets.yaml",
    "echo x | tee oracle/HA_VERSION",
    "dd if=/dev/zero of=oracle/golden/x",
    "FOO=1 sed -i x .github/workflows/verify.yml",
    "cd oracle && sed -i s/a/b/ crates/marge/src/x.rs && cp x oracle/src/y",
    # Relative to an earlier cd, and whole trees (the review at c1ba6bf).
    "cd oracle && rm golden/a.json",
    "cd oracle/src && sed -i s/a/b/ oracle/driver.py",
    "cd /home/user/marge2/oracle && rm -r golden",
    "find oracle/golden -name '*.json' -delete",
    "find oracle -name x -exec rm {} +",
    "rm -rf oracle",
    "cd oracle && rm -rf .",
    "git reset --hard",
    "git reset --hard HEAD~3",
    "cd crates && git reset --hard origin/main",
    "git clean -fdx",
    "git checkout .",
])
def test_shell_writes_to_the_verification_layer_ask(command):
    assert asks("Bash", command=command)


@pytest.mark.parametrize("command", [
    "grep -n foo oracle/src/oracle/driver.py 2>&1 | head",
    "sed -n 1,10p oracle/src/oracle/driver.py 2>/dev/null",
    "git diff oracle/src/",
    "cd oracle && uv run oracle record foo",
    "sed -i s/a/b/ crates/marge/src/mqtt.rs",
    # Running or reading a guarded file, with output elsewhere (the review at 8b9a3e1).
    "scripts/verify.sh > /tmp/log 2>&1",
    "scripts/verify.sh 2>&1 | tee /tmp/verify.log",
    "bash scripts/verify.sh >log; echo $?",
    "cp oracle/golden/a.json /tmp/",
    "cat oracle/HA_VERSION > /tmp/v",
    "git log -- oracle/golden/",
    "cd oracle && rm scenarios/x.yaml",
    "cd crates && rm -rf target",
    "find oracle -name '*.pyc'",
    "find /tmp/x -delete",
    "git reset --soft HEAD~1",
    "cp x oracle/",
    "rm -rf crates/marge/target",
])
def test_reads_and_other_writes_do_not_ask(command):
    assert not asks("Bash", command=command)
