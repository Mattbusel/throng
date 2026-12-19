from uniq.dedupe import dedupe

def test_removes_repeats():
    assert sorted(dedupe([3, 1, 3, 2, 1])) == [1, 2, 3]

def test_keeps_first_seen_order():
    assert dedupe(["b", "a", "b", "c", "a"]) == ["b", "a", "c"]
