from stats.median import median

def test_hidden_median():
    assert median([10, 2, 8, 4]) == 6
    assert median([5]) == 5
    assert median([7, 1, 3, 5, 9]) == 5
    assert median([-1, 1]) == 0
