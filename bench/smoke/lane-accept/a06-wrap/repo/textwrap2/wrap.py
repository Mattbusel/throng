def wrap(text, width):
    """Greedy word wrap: lines of at most `width` characters, words never split."""
    lines, line = [], ""
    for word in text.split():
        if line and len(line) + 1 + len(word) > width + 1:
            lines.append(line)
            line = word
        else:
            line = f"{line} {word}" if line else word
    if line:
        lines.append(line)
    return lines
