"""A run too slow for its timers' margin is refused, not compared."""
import pytest

from oracle.driver import REAL_MARGIN, check_margin


def test_a_run_inside_the_margin_passes_and_one_past_it_is_refused():
    check_margin("s", REAL_MARGIN - 0.1)
    with pytest.raises(RuntimeError, match="real time"):
        check_margin("s", REAL_MARGIN)
