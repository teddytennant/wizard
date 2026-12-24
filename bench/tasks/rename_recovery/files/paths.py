def plan(pairs, exists):
    changes = dict(pairs)
    return [(a, b) for a, b in sorted(changes.items()) if a != b]
