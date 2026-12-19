from uniq.dedupe import dedupe

def test_hidden_dedupe():
    assert dedupe([5, 4, 5, 3, 4, 1]) == [5, 4, 3, 1]
    assert dedupe([]) == []
    assert dedupe(["z", "y", "z", "x"]) == ["z", "y", "x"]
