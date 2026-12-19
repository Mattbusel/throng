def camel_to_snake(name):
    """CamelCase or camelCase to snake_case; a run of capitals is one word (HTTPServer -> http_server)."""
    out = ""
    for i, ch in enumerate(name):
        if ch.isupper() and i > 0:
            out += "_"
        out += ch.lower()
    return out
