LIMIT = 65535


def plan(base, target):
    out = []
    start = i = 0
    while i < len(target):
        n = 4
        p = base.find(target[i:i+n])
        if p < 0 or i+n > len(target):
            i += 1
            continue
        while n < LIMIT and i+n < len(target) and base[p+n:p+n+1] == target[i+n:i+n+1]:
            n += 1
        if start < i:
            out.append(('add', target[start:i]))
        out.append(('copy', p, n))
        start = i = i+n
    if start < i:
        out.append(('add', target[start:i]))
    return out


if __name__ == '__main__':
    assert plan(b'boot', b'boo') == [('copy', 0, 3)]
