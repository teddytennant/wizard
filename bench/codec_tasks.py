"""Blind incremental codec repairs: ticket, starter files, private regression."""

TASKS = {}

# Each oracle annotates its events with the exact prefix length that releases
# them (one past the wire for EOF). Check timing, not just concatenated output.
_STREAM = r"""from random import Random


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
"""

TASKS["contact_folds"] = (
    r"""Repair the address-book interchange in fields.py and contacts.py. Run
contacts.py. A property is (name, tuple of (key,value) parameters in input
order, tuple of one or more text items). Names and keys match ASCII
[A-Za-z][A-Za-z0-9-]*; return uppercase and forbid duplicate keys ignoring
case. All text is Unicode scalar values. No trimming or normalization.

fields.parse(body) takes unfolded bytes. Strict UTF-8 grammar:
  name followed by zero or more ;key=value then : then comma-separated items.
  Parameter value: either nonempty unquoted text containing none of ; : "
  or double quoted, doubling any embedded double quote. Nothing else escapes
  inside parameters. Neither form may contain CR or LF.
  Items may be empty. Backslash escapes ONLY \\, \, (comma), \n (LF), \r (CR).
  Raw CR/LF forbidden; other characters including quotes and colons literal.
Raise ValueError for malformed bodies.

contacts.render(prop, width) returns bytes. Accept mixed case names and keys,
emit uppercase. Reject invalid properties with ValueError. Use unquoted
parameters whenever legal. Escape only as required. Fold greedily into
physical lines of at most width bytes (integer >=5), not counting each
mandatory CRLF. Every continuation starts with one extra space counting
against width. Never split a UTF-8 character, doubled quote inside a value,
or item escape. Otherwise take the longest fitting prefix, even inside names.

contacts.Reader().feed(bytes) accepts arbitrary chunks and returns a list
of (zero-based raw byte start, property or None on error). LF ends a physical
line; remove one adjacent preceding CR too. If the very next byte is space
or tab, discard that byte and join the next line BEFORE decoding, even in
mid-character or escape. No width restriction on input. Emit each logical
line immediately on seeing the first non-continuation byte after its LF
(that byte starts the next line). Even blank or malformed lines follow this
rule and yield one error each; initial whitespace has no special treatment.
finish() emits the last started logical line even without a terminator, then
returns [] on repeats. No feed after finish. Linear time even bytewise;
retain only the current logical line between calls.""",
    {
        "fields.py": r"""def parse(body):
    head, text = body.decode().split(':', 1)
    name, *params = head.split(';')
    pairs = tuple(tuple(p.split('=', 1)) for p in params)
    return name.upper(), pairs, tuple(text.split(','))


def format_body(prop):
    name, params, items = prop
    head = name + ''.join(f';{k}={v}' for k, v in params)
    return (head + ':' + ','.join(items)).encode()
""",
        "contacts.py": r"""from fields import parse, format_body


def render(prop, width):
    body = format_body(prop)
    parts = [body[i:i+width] for i in range(0, len(body), width)]
    return b'\r\n '.join(parts) + b'\r\n'


class Reader:
    def __init__(self):
        self.buf = b''
        self.start = 0

    def feed(self, data):
        rows = (self.buf + data).split(b'\n')
        self.buf = rows.pop()
        out = []
        for row in rows:
            out.append((self.start, parse(row.strip())))
            self.start += len(row) + 1
        return out

    def finish(self):
        return self.feed(b'\n') if self.buf else []


if __name__ == '__main__':
    p = ('TEL', (('X', 'a:b'),), ('1,2', ''))
    r = Reader()
    assert r.feed(render(p, 8)) == []
    assert r.finish() == [(0, p)]
""",
    },
    _STREAM
    + r"""from bisect import bisect_right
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
""",
)

TASKS["scanline_pack"] = (
    """Fix the grayscale strip codec in pixels.py and strip.py. Run strip.py.
Rows are bytes, one byte per pixel, fixed width 1..16384. A body consists
of consecutive packets starting at column 0. For control byte c:
* 0..127: take the following c+1 bytes literally.
* 128..191: repeat the following single byte c-126 times.
* 192..255: copy c-191 pixels from the same columns of the previous good
  row (illegal if none yet). No payload.

pixels.unpack(body, width, above=None) returns row bytes. Accept ANY packet
sequence producing exactly width pixels with no leftovers, else ValueError.
pixels.pack(row, above=None) returns canonical body bytes: minimize total
byte length, then number of packets, then lexicographic order of the entire
body (unsigned bytes, smallest wins). above when supplied is a full row of
the same width. Support full widths with O(width) space, not a string for
every prefix/suffix.

strip.Writer(width).write(row) returns one frame as bytes: 2-byte unsigned
little-endian BODY length, then canonical body. Remember this row as above
for the next write. Wrong row length: ValueError, no change.
strip.Reader(width).feed(bytes) accepts arbitrary chunks and returns a list
of all frames completed by this call, each as row bytes or None for malformed
body. Always consume exactly the advertised frame even on error; never emit
early. A bad frame leaves the predictor unchanged. finish() returns [None]
for a partial final frame (including partial header), otherwise []; repeats
return []. No feed after finish. Both reader and writer start without a
predictor. Decode in linear time even bytewise; between calls keep only
the predictor and any unfinished frame.""",
    {
        "pixels.py": r"""def pack(row, above=None):
    if row == above:
        return bytes([191 + len(row)])
    return bytes([len(row) - 1]) + row


def unpack(body, width, above=None):
    out = bytearray()
    i = 0
    while i < len(body):
        c = body[i]
        i += 1
        if c < 128:
            out.extend(body[i:i+c+1])
            i += c + 1
        elif c < 192:
            out.extend(body[i:i+1] * (c - 127))
            i += 1
        else:
            out.extend(above[:c-191])
    return bytes(out)
""",
        "strip.py": r"""from pixels import pack, unpack


class Writer:
    def __init__(self, width):
        self.width = width
        self.above = None

    def write(self, row):
        body = pack(row, self.above)
        self.above = row
        return len(body).to_bytes(2, 'little') + body


class Reader:
    def __init__(self, width):
        self.width = width
        self.above = None
        self.buf = b''

    def feed(self, data):
        self.buf += data
        if len(self.buf) < 2:
            return []
        end = 2 + int.from_bytes(self.buf[:2], 'little')
        if end > len(self.buf):
            return []
        self.above = unpack(self.buf[2:end], self.width, self.above)
        self.buf = self.buf[end:]
        return [self.above]

    def finish(self):
        return []


if __name__ == '__main__':
    w = Writer(4)
    assert w.write(b'zzzz') == b'\x02\x00\x82z'
    assert Reader(4).feed(b'\x01\x00\xc3') == [None]
""",
    },
    _STREAM
    + r"""from itertools import product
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
""",
)

TASKS["midi_capture"] = (
    """Repair the live MIDI capture codec across messages.py and capture.py.
Use this exact byte dialect (numbers here are hex). Run capture.py.

capture.Reader(limit).feed(bytes) accepts arbitrary chunks. Return a list of
(start, message) events in COMPLETION order, immediately as determined. start
is the absolute zero-based input byte offset of the first byte actually used
for that message. message is complete bytes including status, or None for an
error. Data bytes are 00..7F; everything else is a status.

* F8..FF are each a one-byte real-time message even inside another message.
  Emit separately; they affect absolutely no state, not even running status.
* 80..EF take two data bytes except C0..DF take one. After completion, more
  data groups reuse the exact last channel status (include it in the output
  but start at the first data byte). All F0..F7 cancel running status.
* F1 and F3 take one data byte, F2 takes two, F6 none. F4, F5 and stray F7
  are each errors. Each orphan data byte is a separate error.
* F0 opens an exclusive message: zero or more data bytes then F7. Include
  both delimiters. limit >= 0 counts only its data bytes. On the first
  excess byte emit one error at the F0 offset; discard further data until a
  non-real-time status, swallowing F7 or processing any other such status
  normally. No further error for that overflow, even at EOF.
* If a non-real-time status interrupts any incomplete message (other than
  the F7 closing an exclusive), emit one error at that message's start, THEN
  handle the new status from scratch. finish() reports any incomplete message
  the same way, returning a list; [] on repeats. No feed after finish.
  Linear time even bytewise, O(limit+1) retained state.

messages.Writer().send(message) takes one complete explicit message as
bytes (no interleaving, no length cap on exclusives). Return bytes for
append to the stream. Omit a channel status iff running status allows it.
Otherwise preserve every byte. Reject malformed messages with ValueError
without changing state. Reader and Writer instances start with no status.""",
    {
        "messages.py": r"""def size(status):
    if status >= 0xf8:
        return 1
    if status >= 0xc0:
        return 2
    return 3


class Writer:
    def __init__(self):
        self.last = None

    def send(self, message):
        status = message[0]
        if len(message) != size(status):
            raise ValueError('wrong length')
        if status == self.last:
            return message[1:]
        self.last = status
        return message
""",
        "capture.py": r"""from messages import size


class Reader:
    def __init__(self, limit):
        self.limit = limit
        self.buf = bytearray()
        self.start = 0

    def feed(self, data):
        self.buf.extend(data)
        out = []
        while self.buf:
            n = size(self.buf[0])
            if n > len(self.buf):
                break
            out.append((self.start, bytes(self.buf[:n])))
            del self.buf[:n]
            self.start += n
        return out

    def finish(self):
        return []


if __name__ == '__main__':
    r = Reader(8)
    assert r.feed(bytes.fromhex('c1 01 02')) == [(0,b'\xc1\1'),(2,b'\xc1\2')]
""",
    },
    _STREAM
    + r"""import re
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
""",
)

TASKS["multipart_roll"] = (
    r"""Repair the multipart photo-roll import/export in parts.py and roll.py.
Run roll.py. token is fixed per roll, 1..70 ASCII alphanumeric or hyphen
bytes. A delimiter line is exactly b'--'+token (open) or b'--'+token+b'--'
(close) followed by CRLF, at stream start or immediately after CRLF. Bare
LF, whitespace suffixes and unterminated lookalikes don't count. Ignore
preamble. Open starts a part; next delimiter (of either kind) ends it.
Close stops processing forever, even before any open. Delimiters take
priority everywhere, even in malformed headers.

Between delimiter lines expect the following, in order:
  Name: sunrise.jpg\r\n
  Codec: raw\r\n
  \r\n
  <wire payload>\r\n
The two header lines may come in either order. Header names are ASCII
case insensitive; exactly one of each, no others. Split at first ': '
(colon and ONE space); preserve all remaining whitespace. Name is nonempty
strict UTF-8 text without CR or LF. Codec value is exactly raw or b64.
Consume a SEPARATE trailing CRLF after the payload even if it's empty.
raw payload is arbitrary bytes. For b64 remove all CRLF pairs anywhere,
then require canonical standard base64 (including required padding, zero
unused bits, no other whitespace). Empty payload valid in both codecs.

parts.decode(part) takes bytes between delimiter lines (including the
payload terminator, NOT the delimiting lines); return (name, payload_bytes)
or raise ValueError. roll.Reader(token).feed(bytes) accepts arbitrary chunks,
returns a list of (opening delimiter's absolute zero-based byte offset,
decoded pair or None on error), emitting immediately on the final LF of
each ending delimiter. Keep scanning after errors. finish() emits one error
for an open part lacking its next delimiter, if any; [] otherwise and on
repeats. No feed after finish. Linear time even bytewise; don't buffer past
parts or entire preamble/epilogue.

roll.dump(token, rows) takes a one-pass iterable of (name, payload_bytes),
returns bytes. No preamble or epilogue; one open per row and one final
close, even for an empty roll. Headers exactly as shown, Name first.
Invalid name: ValueError. Always use raw UNLESS that would introduce a
delimiter line in the payload (including via the added CRLF); then use
b64 wrapped at 76 characters with CRLF BETWEEN lines only. Roundtrip
arbitrary payloads, including trailing newlines and delimiter lookalikes.""",
    {
        "parts.py": r"""import base64


def decode(part):
    header, payload = part.split(b'\r\n\r\n', 1)
    fields = dict(line.split(b': ') for line in header.splitlines())
    if fields[b'Codec'] == b'b64':
        payload = base64.b64decode(payload)
    return fields[b'Name'].decode(), payload.strip()


def encode(name, payload):
    return b'Name: ' + name.encode() + b'\r\nCodec: raw\r\n\r\n' + payload + b'\r\n'
""",
        "roll.py": r"""from parts import encode, decode


def dump(token, rows):
    marker = b'--' + token
    return b''.join(marker + b'\r\n' + encode(*row) for row in rows) + marker + b'--\r\n'


class Reader:
    def __init__(self, token):
        self.marker = b'--' + token
        self.buf = b''
        self.offset = 0

    def feed(self, chunk):
        parts = (self.buf + chunk).split(self.marker)
        self.buf = parts.pop()
        out = []
        for part in parts:
            if part:
                out.append((self.offset, decode(part.lstrip())))
            self.offset += len(self.marker) + len(part)
        return out

    def finish(self):
        return []


if __name__ == '__main__':
    p = ('night', b'--abc')
    assert Reader(b'abc').feed(dump(b'abc', [p])) == [(0, p)]
""",
    },
    _STREAM
    + r"""import base64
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
""",
)
