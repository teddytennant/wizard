from hunks import groups, render


def merge(base, left, right):
    result = bytearray()
    conflicts = []
    pos = 0
    for a,b,g in groups(left,right):
        result.extend(base[pos:a])
        x,y = (render(base,a,b,g,s) for s in (0,1))
        if x != y and base[a:b] not in (x,y):
            conflicts.append(((a,b),(a,a+len(x)),(a,a+len(y)),(a,a+len(x))))
        result.extend(y if x == base[a:b] else x)
        pos = b
    result.extend(base[pos:])
    return bytes(result), conflicts


if __name__ == '__main__':
    assert merge(b'ab',[(0,1,b'')],[(1,2,b'x')]) == (b'x',[])
    assert merge(b'ab',[(0,1,b'')],[(0,1,b'c')]) == (
        b'b',[((0,1),(0,0),(0,1),(0,0))])
