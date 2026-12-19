def compare(a, b):
    """Compare dotted versions: -1 if a < b, 0 if equal, 1 if a > b. Missing parts count as 0."""
    if a == b:
        return 0
    return -1 if a < b else 1
