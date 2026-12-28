from itertools import product
from random import Random
from film import read, write
from press import expose


def packet(raw):
    # Enumerate packetizations on small rows; compare whole plans.
    if not raw:
        yield (), b'\x80'
    for n in range(1, len(raw)+1):
        for tail, data in packet(raw[n:]):
            yield (-n,)+tail, bytes([n-1])+raw[:n]+data
            if n >= 2 and len(set(raw[:n])) == 1:
                yield (-n,)+tail, bytes([257-n])+raw[:1]+data


def best(raw):
    return min(packet(raw), key=lambda p: (len(p[1]), p[0]))[1]


for size in range(1, 8):
    for values in product((128, 255), repeat=size):
        raw = bytes(values)
        row = bytes((v >> i) & 1 for v in values for i in range(8))
        assert write([row]) == best(raw), raw
        assert read(8*size, 1, bytes([size-1])+raw+b'\x80') == [row]
        assert read(8*size, 1, best(raw)) == [row]

assert read(9, 1, bytes([0, 1, 0, 0, 128])) == [b'\1'+bytes(8)]
for bad in ([], [128], [0], [0, 1], [0, 1, 128], [0, 2, 128, 128], [255],
            [0, 1, 0, 2, 128], [1, 0, 128, 128], [0, 0, 128, 0], [255, 0, 128, 0]):
    for fn, args in [(read, (9, 1, bytes(bad))),
                     (expose, (1, 1, [(9, 1, bytes(bad), -10, 20, 1, 'ink')]))]:
        try:
            fn(*args)
        except ValueError:
            continue
        raise AssertionError((fn, bad))

r = Random(818)
for _ in range(140):
    width, height = r.randint(4, 26), r.randint(3, 16)
    screen = [0]*height
    layers = []
    for i in range(10):
        w, h = r.randint(1, 22), r.randint(1, 11)
        rows = [r.getrandbits(w) for _ in range(h)]
        data = b''.join(best(row.to_bytes((w+7)//8, 'little')) for row in reversed(rows))
        x, y = r.randint(-2, width+1), r.randint(-2, height+1)
        k, mode = r.randrange(4), r.choice(['ink', 'erase', 'xor'])
        layers.append((w, h, data, x, y, k, mode))
        for a in range(width):
            for b in range(height):
                dx, dy = a-x, b-y
                u, v = [(dx,dy), (dy,-dx), (-dx,-dy), (-dy,dx)][k]
                if 0 <= u < w and 0 <= v < h and rows[v] >> u & 1:
                    mask = 1 << a
                    screen[b] = {'ink': screen[b] | mask, 'erase': screen[b] & ~mask,
                                 'xor': screen[b] ^ mask}[mode]
    expected = b''.join(best(row.to_bytes((width+7)//8, 'little')) for row in reversed(screen))
    assert expose(width, height, iter(layers)) == expected, layers

# A full-length literal followed by one more byte, and a run split at the cap.
row = bytes((x >> i) & 1 for x in range(129) for i in range(8))
assert write([row]) == bytes([127, *range(128), 0, 128, 128])
assert write([bytes(129*8)]) == bytes([129, 0, 0, 0, 128])
solid = (bytes([129, 255])*32+b'\x80')*16
rows = [b'\1'*32768]*16
assert write(rows) == solid and read(32768, 16, solid) == rows
open("_passed", "w").close()
