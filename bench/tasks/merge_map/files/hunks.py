def groups(left, right):
    edits = sorted((a,b,s,data) for s,side in enumerate((left,right))
                   for a,b,data in side)
    while edits:
        a,b,s,data = edits.pop(0)
        group = [(a,b,s,data)]
        while edits and edits[0][0] <= b:
            group.append(edits.pop(0))
        yield a,b,group


def render(base, a, b, group, side):
    parts = []
    for lo,hi,s,data in group:
        if s == side:
            parts.extend([base[a:lo],data])
            a = hi
    return b''.join(parts)+base[a:b]
