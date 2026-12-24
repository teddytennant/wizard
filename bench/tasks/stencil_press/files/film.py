def write(rows):
    out = bytearray()
    for row in rows:
        packed = bytes(sum(bit << (7-i) for i, bit in enumerate(row[j:j+8]))
                       for j in range(0, len(row), 8))
        out.append(len(packed)-1)
        out.extend(packed)
        out.append(128)
    return bytes(out)


def read(width, height, data):
    rows = []
    p = 0
    for _ in range(height):
        raw = bytearray()
        while data[p] != 128:
            n = data[p]+1
            raw.extend(data[p+1:p+1+n])
            p += n+1
        p += 1
        rows.append(bytes(x >> i & 1 for x in raw for i in reversed(range(8)))[:width])
    return rows
