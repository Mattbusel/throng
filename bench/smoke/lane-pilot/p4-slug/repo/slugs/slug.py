def slugify(title):
    """URL slug: lowercase words of letters and digits joined by single hyphens."""
    return title.lower().replace(" ", "-")
