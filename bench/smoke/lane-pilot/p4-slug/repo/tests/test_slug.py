from slugs.slug import slugify

def test_plain_words():
    assert slugify("Hello World") == "hello-world"

def test_punctuation_and_extra_spaces():
    assert slugify("  Hello,   World! 2026 ") == "hello-world-2026"
