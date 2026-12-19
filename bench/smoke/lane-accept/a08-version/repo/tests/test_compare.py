from semver2.compare import compare

def test_equal():
    assert compare("1.2.3", "1.2.3") == 0

def test_numeric_not_text_order():
    assert compare("1.10.0", "1.9.0") == 1
