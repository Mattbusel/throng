from textstats.count import word_count

def test_simple_sentence():
    assert word_count("the quick brown fox") == 4

def test_runs_of_whitespace_and_newlines():
    assert word_count("  the  quick\nbrown   fox  ") == 4
