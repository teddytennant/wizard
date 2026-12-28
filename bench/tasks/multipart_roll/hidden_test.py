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
import base64
import re
from parts import decode
from roll import Reader, dump

rng = Random(1941)
eol = b'\r\n'
raw = b'Name: n\r\nCodec: raw\r\n\r\n'
arm = raw.replace(b'raw',b'b64')

# Build the expected wire and byte positions from labelled parts, not by
# parsing it. Detect collisions independently by whole-line regex search.
for token in (b'x', b'A--a-', b'---', b'm'*70):
    mark = b'--'+token
    open_line, close = mark+eol, mark+b'--'+eol
    collision = re.compile(rb'(?:^|\r\n)'+re.escape(mark)+rb'(?:--)?(?:\r\n|\Z)')
    rows = []
    def put(p): rows.append((' 📷: e\u0301\t '+str(len(rows))+' ',p))
    for left in (b'',b'\n',b'a\r',b'\r\n',b'\x00\r\n\r\n'):
        for right in (b'',b'--',b'-',b'\r',b'\n',b' \r\n',b'\r\nX',b'--\r\nY'):
            put(left+mark+right)
    for n in range(51,121):
        blob = rng.randbytes(n)
        put(blob)
        put(blob+eol+mark+rng.choice([b'',b'--',eol+blob]))
    put(b''); put(b'\r\n'); put(b'\0\t\r\r\n'); put(bytes(range(256)))
    for name in ('', 'x\ny','z\r','\ud800'):
        rejects(dump,token,iter([('n',b''),(name,b'x')]))
    assert dump(token,iter(())) == close
    wire = bytearray()
    events = []
    for i,(name,payload) in enumerate(rows):
        start = len(wire)
        wire.extend(open_line)
        wire.extend(b'Name: '+name.encode()+eol)
        if collision.search(payload):
            wire.extend(b'Codec: b64'+eol*2)
            wire.extend(base64.encodebytes(payload).rstrip(b'\n').replace(b'\n',eol))
        else: wire.extend(b'Codec: raw'+eol*2+payload)
        wire.extend(eol)
        events.append((len(wire)+len(open_line if i+1<len(rows) else close),(start,rows[i])))
    wire.extend(close)
    actual = dump(token, iter(rows))
    assert type(actual) is bytes and actual == wire
    check(lambda:Reader(token),actual,events)

    # Every opening delimiter also closes the preceding part, even when
    # the part has no bytes at all or its headers never ended.
    pre = b'xx'+open_line+mark+b' \r\n'+mark+b'\n'+close+eol
    wire = bytearray(pre+open_line)
    events = []
    def add(body, expected=None):
        if expected is None: rejects(decode,body)
        else: assert decode(body) == expected
        at = len(wire)-len(open_line)
        wire.extend(body+open_line)
        events.append((len(wire),(at,expected)))
    # No CRLF after z: invalid standalone part, but an opening marker
    # appended here is mid-line payload, not a delimiter.
    rejects(decode,raw+b'z')
    add(raw+b'z'+open_line+raw+eol, ('n', b'z'+open_line+raw))
    for bad in [b'',eol,raw,b'Codec: raw\r\n\r\n\r\n',
                b'NAME: a\r\n'+raw+eol,b'Codec: raw\r\n'+raw+eol,b'X: y\r\n'+raw+eol,
                raw.replace(b'raw',b'RAW')+eol,raw.replace(b': ',b':')+eol,
                raw.replace(b': n',b': \xff')+eol,raw.replace(b': n',b': ')+eol,
                raw.replace(b': n',b': a\nb')+eol,raw.replace(b': n',b': \rx')+eol]:
        add(bad)
        add(raw+b'  a\n\r\n\0'+eol,('n',b'  a\n\r\n\0'))
    for text in (b'AB==',b'AAB=',b'AA=',b'AAAA=',b'=',b'====',b'AA==AA==',
                 b'AA==\n',b'\rAA==',b'AA ==',b'--__',b'A',b'AA===',b'\xff'):
        add(arm+text+eol)
    for n in range(127):
        payload = rng.randbytes(n)
        text = eol.join(bytes([b]) for b in base64.b64encode(payload))
        add(b'cOdEC: b64\r\nnaMe:  a: b \r\n\r\n'+text+eol*2,(' a: b ',payload))
    wire.extend(raw+mark+b'--')
    events.append((len(wire)+1,(len(wire)-len(raw)-len(mark)-2-len(open_line),None)))
    check(lambda:Reader(token),bytes(wire),events)
    for prefix in (b'',pre,close):
        check(lambda:Reader(token),prefix+close+actual,[])
    for tail in (b'',raw+eol,raw+eol+close[:-1]):
        data = open_line+tail
        check(lambda:Reader(token),data,[(len(data)+1,(0,None))])
    payload = b'a'*93000 + (eol+mark+b'---')*200
    data = open_line+raw+payload+eol+close
    check(lambda:Reader(token),data,[(len(data),(0,('n',payload)))])
open("_passed", "w").close()
