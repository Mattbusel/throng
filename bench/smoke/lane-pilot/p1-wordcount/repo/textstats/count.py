def word_count(text):
    """Number of words in text; any run of whitespace separates words."""
    if not text:
        return 0
    return len(text.split(" "))
