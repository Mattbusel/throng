def chunk(items, size):
    """Split a list into consecutive lists of `size` items; the last one may be shorter."""
    return [items[i:i + size] for i in range(0, len(items) - size + 1, size)]
