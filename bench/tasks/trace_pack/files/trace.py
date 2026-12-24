from bits import block, read


def pack(samples):
    xs = list(samples)
    out = bytearray(len(xs).to_bytes(4, 'little'))
    for start in range(0, len(xs), 32):
        last = 0
        codes = []
        for x in xs[start:start+32]:
            d = x-last
            codes.append((d<<1) ^ (d>>63))
            last = x
        out.extend(block(codes))
    return bytes(out)


def unpack(blob):
    pos = 4
    xs = []
    n = int.from_bytes(blob[:pos], 'little')
    while len(xs) < n:
        codes, pos = read(blob, pos, min(n-len(xs),32))
        last = 0
        for c in codes:
            last += (c>>1) ^ -(c&1)
            xs.append(last)
    return xs


if __name__ == '__main__':
    assert pack([0]) == bytes.fromhex('01000000 00 00')
    assert unpack(pack(range(60))) == list(range(60))
