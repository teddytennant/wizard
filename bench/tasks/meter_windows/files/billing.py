from dial import spans


def bill(readings, modulus, changes, lo, hi):
    bands = dict(changes)
    totals = {}
    for a, b, units in spans(readings, modulus):
        if lo <= a < hi:
            start = max((t for t in bands if t <= a), default=None)
            if start is not None:
                totals[bands[start]] = b-a, units
    return totals


if __name__ == '__main__':
    log = [(0, 1, 4), (12, 1, 28)]
    assert bill(log, 100, [(0, 'A'), (4, 'B')], 2, 7) == {'A': (2, 4), 'B': (3, 6)}
