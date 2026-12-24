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
from bisect import bisect_right
from fields import parse
from contacts import Reader, render

rng = Random(523)

def atoms(p, quote_all):
    name, params, items = p
    yield from name
    for key, value in params:
        yield from ';' + key + '='
        if quote_all or not value or set(value) & set(';:"'):
            yield '"'
            for c in value: yield c * 2 if c == '"' else c
            yield '"'
        else: yield from value
    yield ':'
    for i, item in enumerate(items):
        if i: yield ','
        for c in item:
            yield {'\\':r'\\', ',':r'\,', '\n':r'\n', '\r':r'\r'}.get(c, c)

# Index all legal cuts first; find line ends by byte offset, not characters.
def canonical(p, width):
    buf = bytearray()
    ends = [0]
    for a in atoms(p, False):
        buf.extend(a.encode())
        ends.append(len(buf))
    lines = []
    start = 0
    while start < len(buf):
        end = ends[bisect_right(ends, start + width - bool(lines))-1]
        lines.append(buf[start:end])
        start = end
    return b'\r\n '.join(lines) + b'\r\n'

wire = bytearray()
events = []
def add(data, p):
    start = len(wire)
    wire.extend(data)
    events.append((len(wire)+1, (start, p)))

for bad in [b' orphan:', b'', b'1a:', b':', b'no', b'a_b:', b'a;=b:',
            b'a;x=1;X=2:b', b'a;k=:', b'a;k="a" :b', b'a;x=a"b:',
            b'a;x="a:",', b'a;x="a"":', b'a;x=a\rb:', b'a;9=a:',
            b'a:\\N', b'a:\\:', b'a:\\', b'a:\rX', b'a:\xed\xa0\x80', b'a:\xf0',
            'é:v'.encode(), 'X;ı=1:v'.encode()]:
    rejects(parse, bad)
    add(bad + b'\r\n', None)
for p in [('',(),('',)), ('A',(),()), ('A',(('x',''),('X','a')),('',)),
          ('a',(('K','\n'),),('',)), ('a',(('A_','a'),),('',)), ('ſ',(),('x',))]:
    rejects(render, p, 8)

chars = ' ,a=b;:\t\\""ß雪🪴\0'
def word(alphabet):
    return ''.join(rng.choices(alphabet, k=rng.randrange(16)))

for i in range(280):
    pairs = tuple(('X-'+str(j), word(chars)) for j in [3,1,2][:rng.randrange(4)])
    items = tuple(word(chars+'\r\n') for _ in range(rng.randrange(1,5)))
    p = 'ADDRESS-2', pairs, items
    mixed = 'Address-2', tuple((k.lower(),v) for k,v in pairs), items
    raw = ''.join(atoms(mixed, True)).encode()
    assert parse(raw) == p
    # Received folds can split even a quoted pair or a UTF-8 sequence.
    folded = bytearray()
    for b in raw:
        if rng.randrange(5) == 0: folded.extend(rng.choice([b'\n\t',b'\r\n ',b'\n \n ']))
        folded.append(b)
    add(folded + b'\n', p)
    w = rng.randrange(5,31)
    actual = render(mixed,w)
    assert type(actual) is bytes and actual == canonical(p,w)
    add(actual,p)
    if i % 8 == 0: add(b'x;K="\n \xff"\n :b\n',None)
add(b'a:  ,\r\n \t', ('A',(),('  ','\t')))
check(Reader,bytes(wire),events)
for raw, last in [(b'X:\r',None),(b'X:\r\n ',('X',(),('',))), (b'\n',None),
                  (b'X:one\n\t\\\n ,\n',('X',(),('one,',)))]:
    check(Reader, raw, [(len(raw)+1,(0,last))])
check(Reader,b'',[])
body = b'N:' + b'\r\n a'*17000
check(Reader,body,[(len(body)+1,(0,('N',(),('a'*17000,))))])
open("_passed", "w").close()
