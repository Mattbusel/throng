from rle.codec import encode

def test_hidden_rle():
    assert encode("a") == "1a"
    assert encode("abc") == "1a1b1c"
    assert encode("zzzzzzzzzzzz") == "12z"
