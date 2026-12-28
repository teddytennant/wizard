def combine(x, y):
    peak = x if x[2] >= y[2] else y
    return x[0]+y[0], x[1]+y[1], *peak[2:]


def adjust(stats, size, a, b):
    total, energy, peak, where = stats
    return a*total + size*b, energy*a*a + size*b*b, abs(a*peak+b), where
