from semver2.compare import compare

def test_hidden_compare():
    assert compare("1.0.9", "1.0.10") == -1
    assert compare("2.0", "2.0.0") == 0
    assert compare("3.1", "3.0.9") == 1
    assert compare("0.9", "0.10") == -1
