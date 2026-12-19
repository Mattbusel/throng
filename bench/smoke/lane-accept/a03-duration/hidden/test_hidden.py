import pytest
from durations.parse import parse_duration

def test_hidden_durations():
    assert parse_duration("45m") == 2700
    assert parse_duration("1h5m10s") == 3910
    assert parse_duration("10s") == 10
    with pytest.raises(ValueError):
        parse_duration("")
