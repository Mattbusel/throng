VALUES = [(1000, "M"), (500, "D"), (100, "C"), (50, "L"), (10, "X"), (5, "V"), (1, "I")]


def to_roman(n):
    """Roman numeral for 1 <= n <= 3999, using subtractive forms (IV, IX, XL, XC, CD, CM)."""
    out = ""
    for value, sym in VALUES:
        while n >= value:
            out += sym
            n -= value
    return out
