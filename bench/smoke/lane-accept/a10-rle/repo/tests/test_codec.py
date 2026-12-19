from rle.codec import encode

def test_empty():
    assert encode("") == ""

def test_last_run_is_kept():
    assert encode("aaabcc") == "3a1b2c"
