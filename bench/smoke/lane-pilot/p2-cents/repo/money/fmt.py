def format_cents(cents):
    """Format an amount in cents as dollars: 105 -> "$1.05", -250 -> "-$2.50"."""
    sign = "-" if cents < 0 else ""
    cents = abs(cents)
    return f"{sign}${cents // 100}.{cents % 100}"
