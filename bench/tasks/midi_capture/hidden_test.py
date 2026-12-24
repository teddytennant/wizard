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
import re
from capture import Reader
from messages import Writer

# Remove real-time bytes and partition the rest into whole runs, one status
# plus all following data. Determine completion offsets in the original wire
# and merge back the independent real-time track with a stable sort.
def timeline(wire, limit):
    events = [(i+1,(i,bytes([b]))) for i,b in enumerate(wire) if b >= 248]
    raw = [i for i,b in enumerate(wire) if b < 248] + [len(wire)]
    track = bytes(b for b in wire if b < 248)
    consumed = -1
    def emit(at, start, data=None):
        events.append((raw[at]+1,(raw[start],data)))
    for run in re.finditer(rb'[\x80-\xf7][\x00-\x7f]*|[\x00-\x7f]+',track):
        a,b = run.span()
        status = track[a]
        i = a + 1
        if status < 128:
            i = a
        elif status < 240:
            length = 1 if status >> 4 in (12,13) else 2
            for j in range(i,max(i+1,b),length):
                start = a if j == i else j
                if j+length <= b: emit(j+length-1,start,track[a:a+1]+track[j:j+length])
                else: emit(b,start)
            continue
        elif status == 240:
            closed = track[b:b+1] == b'\xf7'
            if closed: consumed = b
            if b-i > limit: emit(i+limit,a)
            elif closed: emit(b,a,track[a:b+1])
            else: emit(b,a)
            continue
        elif status in (241,242,243,246):
            end = i + {241:1,242:2,243:1,246:0}[status]
            if end <= b: emit(end-1,a,track[a:end])
            else: emit(b,a)
            i = end
        elif a != consumed: emit(a,a)
        for orphan in range(i,b): emit(orphan,orphan)
    return sorted(events,key=lambda x:x[0])

rng = Random(951)
for text in ('','81','81 01 ff 02 03 fa','f0 f8','f0 12 34 56 78 7f f8',
             '90 00 01 02 f6 03 f7 04 c2 05 ff 06 07 f3 08 09',
             'f0 01 02 f8 03 f7 00 f0 f0 f7 f2 02 f4 7f 90 f6 f1 f5',
             'f0 01 02 03 04 ff 05 06 c3 00 01 f0 01 02 f7 f7 01'):
    data = bytes.fromhex(text)
    for cap in (0,2,3,9): check(lambda:Reader(cap),data,timeline(data,cap))

# Include malformed system runs, incomplete running groups, real-time bursts
# on both sides of every status, and interruptions by the same status.
for cap in (0,1,4,27):
    data = bytearray(rng.randbytes(2300))
    for i in range(670):
        s = rng.choice([240,240,144,rng.randrange(128,248)])
        data.extend([rng.randrange(248,256),s,s])
        data.extend(rng.choices([*range(32),*range(248,256)],k=rng.randrange(22)))
    data = bytes(data)
    check(lambda:Reader(cap),data,timeline(data,cap))

# Construct a separate valid performance, including all channel/status pairs.
w = Writer()
wire = bytearray()
msgs = []
last = None
def play(m):
    global last
    expected = m[1:] if last == m[0] else m
    if m[0] < 248: last = m[0] if m[0] < 240 else None
    got = w.send(m)
    assert type(got) is bytes and got == expected, (m,got,expected)
    wire.extend(expected)
    msgs.append(m)

for status in range(128,240):
    m = bytes([status,0]) + (b'' if 192 <= status < 224 else b'\x7f')
    play(m); play(m)
    for rt in range(248,256): play(bytes([rt])); play(m)
    for bad in (b'',m[:1],m+b'\0',m[:-1]+b'\xff',m[1:],b'\xf7',b'\xf5',b'\xf4',
                b'\xf6\x00',b'\xf8\xf8',b'\xf3',b'\xf2\x01',b'\xf1\x81',
                b'\xf0',b'\xf0\x00',b'\xf0\xf7\xf7',b'\xf0\xfe\xf7',b'\xf0\xf7x'):
        rejects(w.send,bad)
        play(m)
    for common in (b'\xf6',b'\xf1\x00',b'\xf2\x7f\x00',b'\xf3\x01',b'\xf0\xf7',b'\xf0abc\xf7'):
        play(common); play(common); play(m)
play(b'\xf0'+b'x'*50000+b'\xf7')
wire = bytes(wire)
events = timeline(wire,50000)
assert [m for _,(_,m) in events] == msgs
check(lambda:Reader(50000),wire,events)
check(lambda:Reader(0),wire, timeline(wire,0),False)

# Independent concurrent captures cannot share running status or offsets.
a,b = Reader(0),Reader(1)
assert a.feed(b'\x80\x01') == b.feed(b'\xf0x') == []
assert a.feed(b'\x00') == [(0,b'\x80\x01\x00')]
assert b.feed(b'\xf7') == [(0,b'\xf0x\xf7')]
assert a.feed(b'xy') == [(3,b'\x80xy')]
open("_passed", "w").close()
