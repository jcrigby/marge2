"""The `config` step rewrites, removes or empties the target's config files."""
import pytest

from oracle.targets import rewrite_config


def test_files_are_rewritten_removed_and_emptied(tmp_path):
    for name in ("automations.yaml", "scripts.yaml", "scenes.yaml"):
        (tmp_path / name).write_text("[]\n")
    rewrite_config(tmp_path, {"automations": [{"alias": "A"}], "remove": ["scripts"], "empty": ["scenes"]})
    assert (tmp_path / "automations.yaml").read_text() == "- alias: A\n"
    assert not (tmp_path / "scripts.yaml").exists()
    assert (tmp_path / "scenes.yaml").read_text() == ""
    rewrite_config(tmp_path, {"remove": ["scripts"]})  # already gone


@pytest.mark.parametrize("changes", [{"bogus": []}, {"remove": ["bogus"]}, {"automations": [], "remove": ["automations"]}])
def test_unknown_or_twice_named_files_are_refused(tmp_path, changes):
    with pytest.raises(ValueError):
        rewrite_config(tmp_path, changes)


def test_helper_files_can_be_rewritten_and_emptied(tmp_path):
    rewrite_config(tmp_path, {"input_boolean": {"flag": {"name": "Flag"}}, "empty": ["input_text"]})
    assert (tmp_path / "input_boolean.yaml").read_text() == "flag:\n  name: Flag\n"
    assert (tmp_path / "input_text.yaml").read_text() == ""
