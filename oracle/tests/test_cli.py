from oracle.cli import outcome


def test_a_scenario_passes_only_without_differences():
    assert outcome(gap=False, differences=0) == "ok"
    assert outcome(gap=False, differences=3) == "fail"


def test_a_known_gap_must_still_differ():
    assert outcome(gap=True, differences=2) == "gap"
    # Closed gaps fail, so they are moved to scenarios/ rather than left waived.
    assert outcome(gap=True, differences=0) == "fail"
