from textwrap2.wrap import wrap

def test_short_text_is_one_line():
    assert wrap("a b c", 10) == ["a b c"]

def test_lines_never_exceed_width():
    assert wrap("aaa bbb ccc", 7) == ["aaa bbb", "ccc"]
    assert all(len(l) <= 6 for l in wrap("aaa bbb ccc ddd", 6))
