from intervals.merge import merge

def test_sorted_input():
    assert merge([[1, 3], [2, 6], [8, 10]]) == [[1, 6], [8, 10]]

def test_unsorted_input():
    assert merge([[8, 10], [1, 3], [2, 6]]) == [[1, 6], [8, 10]]
