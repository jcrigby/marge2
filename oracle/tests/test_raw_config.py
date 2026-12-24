"""A configuration given as text reaches the file as it is."""
import yaml

from oracle.targets import as_yaml


def test_text_is_kept_and_anything_else_is_quoted_where_it_matters():
    assert as_yaml("- delay: 10:30\n") == "- delay: 10:30\n"
    assert yaml.safe_load(as_yaml([{"delay": "10:30", "to": "on"}])) == [{"delay": "10:30", "to": "on"}]
