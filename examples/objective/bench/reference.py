"""Frozen copy of the original implementation: the correctness oracle and the speed baseline."""


def sort(xs):
    out = []
    for x in xs:
        i = len(out)
        while i > 0 and out[i - 1] > x:
            i -= 1
        out.insert(i, x)
    return out
