import re


def parse_duration(text):
    """Seconds in a duration such as "1h30m", "45m", "2h" or "1h5m10s"."""
    m = re.fullmatch(r"(?:(\d+)h)?(?:(\d+)m)?(?:(\d+)s)?", text.strip())
    if not m or not text.strip():
        raise ValueError(text)
    h, mi, s = (int(g) if g else 0 for g in m.groups())
    return h * 3600 + mi + s
