from money.fmt import format_cents

def test_whole_dollars():
    assert format_cents(1250) == "$12.50"

def test_small_cents_are_zero_padded():
    assert format_cents(105) == "$1.05"
    assert format_cents(-7) == "-$0.07"
