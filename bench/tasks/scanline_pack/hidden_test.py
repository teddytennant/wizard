from random import Random


def rejects(fn, *args):
    try: fn(*args)
    except ValueError: return
    raise AssertionError((fn, args))


def check(make, wire, events, bytewise=True):
    cuts = Random(971 + len(wire))
    for width in (0, 7, 61, 1 if bytewise else 503):
        reader = make()
        assert reader.feed(b'') == []
        pos = i = 0
        while pos < len(wire):
            stop = min(len(wire), pos + cuts.randint(1, width)) if width else len(wire)
            got = reader.feed(wire[pos:stop])
            want = []
            while i < len(events) and events[i][0] <= stop:
                want.append(events[i][1])
                i += 1
            assert got == want, (pos, stop, got, want)
            assert reader.feed(b'') == []
            pos = stop
        assert reader.finish() == [e for _, e in events[i:]]
        assert reader.finish() == []
from itertools import product
from struct import pack as binary
from pixels import pack, unpack
from strip import Reader, Writer

# Deliberately expensive short-row oracle. Try every possible last packet,
# comparing whole prefix encodings, including the packet count tie-break.
def optimal(row, above):
    best = [(0,0,b'')]
    for end in range(1,len(row)+1):
        ways = []
        for i in range(max(0,end-128),end):
            n = end-i
            part = row[i:end]
            packets = [bytes([n-1])+part]
            if 2 <= n <= 65 and part.count(part[:1]) == n:
                packets.append(bytes([126+n,part[0]]))
            if n <= 64 and above is not None and above[i:end] == part:
                packets.append(bytes([191+n]))
            size,count,prefix = best[i]
            ways.extend((size+len(p),count+1,prefix+p) for p in packets)
        best.append(min(ways))
    return best[-1][-1]

# Enumerate predictor overlaps, including cases where a local match costs
# more than extending a literal, and equal-size choices with different counts.
for n in range(1,6):
    rows = list(map(bytes,product([0,255],repeat=n)))
    for row in rows:
        for above in [None]+rows:
            assert pack(row,above) == optimal(row,above), (row,above)

rng = Random(1210)
def frame(body): return binary('<H',len(body))+body

def stream(n):
    wire = bytearray()
    events = []
    above = None
    writer = Writer(n)
    def send(body, row):
        wire.extend(frame(body))
        events.append((len(wire),row))
    def bad(body):
        rejects(unpack,body,n,above)
        send(body,None)
    bad(b'\xc0'*n)
    bad(b'')
    for j in range(22):
        if j % 6 == 0: row = bytes([j])*n
        elif j % 6 == 1: row = above
        elif j % 6 == 2: row = rng.randbytes(n)
        elif j % 6 == 3: row = bytes(rng.choice([0,255,2]) for _ in range(n))
        else:
            row = bytearray(above)
            for _ in range(3):
                a,b = sorted(rng.choices(range(n+1),k=2))
                row[a:b] = bytes([j])*(b-a)
            row = bytes(row)
        body = optimal(row,above)
        got = pack(row,above)
        assert type(got) is bytes and got == body, (row,above,got,body)
        assert unpack(body,n,above) == row
        rejects(writer.write,row[:-1])
        rejects(writer.write,row+b'!')
        data = writer.write(row)
        assert type(data) is bytes and data == frame(body)
        send(body,row)
        above = row
        bad(body[:-1]); bad(body+b'\x00!'); bad(b'\x80'); bad(b'\xc0'*(n+1))
        send(b'\xc0'*n,row)
        # A nonoptimal absolute frame must still replace the predictor.
        other = rng.randbytes(n)
        literal = b''.join(bytes([0,x]) for x in other)
        assert unpack(literal,n,above) == other
        send(literal,other)
        send(b'\xc0'*n,other)
        send(b''.join(bytes([0,x]) for x in row),row)
    check(lambda:Reader(n), bytes(wire),events)
    tail = frame(b'\xc0'*n)
    for cut in sorted({1,2,len(tail)-1}):
        check(lambda:Reader(n),tail[:cut],[(cut+1,None)])

for width in (1,2,7,63,64,65,66,129,137): stream(width)
check(lambda:Reader(1),b'',[])
# A huge advertised body with immediate overrun still occupies its whole frame.
wire = frame(b'\xff'*65535)+frame(b'\0x')
check(lambda:Reader(1),wire,[(65537,None),(len(wire),b'x')])

# At scale use analytic answers. No repeats, so the first literal is the
# shortest possible that doesn't force another packet; likewise for copies.
n = 12289
row = bytes(range(256))*48 + b'\0'
body = b'\0\0' + b''.join(b'\x7f'+row[i:i+128] for i in range(1,n,128))
copy = b'\xc0' + b'\xff'*192
w = Writer(n)
assert w.write(row) == frame(body) and w.write(row) == frame(copy)
wire = frame(body)+frame(copy)
check(lambda:Reader(n),wire,[(len(body)+2,row),(len(wire),row)])
open("_passed", "w").close()
