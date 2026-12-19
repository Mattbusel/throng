def encode(text):
    """Run-length encode: "aaabcc" -> "3a1b2c"."""
    out = ""
    prev, count = None, 0
    for ch in text:
        if ch == prev:
            count += 1
        else:
            if prev is not None:
                out += f"{count}{prev}"
            prev, count = ch, 1
    return out
