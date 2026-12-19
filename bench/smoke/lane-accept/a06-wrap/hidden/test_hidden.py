from textwrap2.wrap import wrap

def test_hidden_wrap():
    text = "the quick brown fox jumps over the lazy dog"
    for width in (5, 9, 10, 15):
        lines = wrap(text, width)
        assert all(len(l) <= width for l in lines), (width, lines)
        assert " ".join(lines) == text
    assert wrap("the quick brown fox", 9) == ["the quick", "brown fox"]
