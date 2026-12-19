from numerals.roman import to_roman

def test_hidden_subtractive_forms():
    cases = {9: "IX", 14: "XIV", 40: "XL", 90: "XC", 400: "CD", 900: "CM", 1994: "MCMXCIV", 3999: "MMMCMXCIX", 2026: "MMXXVI"}
    for n, want in cases.items():
        assert to_roman(n) == want, n
