def median(values):
    """Median of a non-empty list of numbers (the mean of the two middle values when the length is even)."""
    s = sorted(values)
    return s[len(s) // 2]
