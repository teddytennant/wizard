def spans(readings, modulus):
    points = sorted((t, x) for t, _, x in readings if x is not None)
    return [(a, b, (y-x) % modulus) for (a, x), (b, y) in zip(points, points[1:])]
