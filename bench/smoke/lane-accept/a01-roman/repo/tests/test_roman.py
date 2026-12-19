from numerals.roman import to_roman

def test_additive():
    assert to_roman(8) == "VIII"

def test_subtractive_four():
    assert to_roman(4) == "IV"
