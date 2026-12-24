from capture import Capture
import struct, zlib, random

# Each stream admits bytes only up to the next explicit fault or flush.
class Stream:
    def __init__(self, tag):
        self.tag, self.buf = tag, bytearray()
    def tell(self): return len(self.buf)
    def write(self, block):
        assert stages[0][0] == self.tag and block
        target = stages[0][1]
        assert len(self.buf) < len(target)
        action = faults.get((self.tag, self.tell()))
        if action:
            if action == 'zero': return 0
            if action == 'none': return None
            if action == 'before': raise fault
        n = min(len(block), 1 + len(self.buf) % 4, len(target)-len(self.buf))
        if faults.get((self.tag, len(target)-1)) and not action:
            n = min(n, len(target)-1-len(self.buf))
        if action == 'after': n = 1
        assert bytes(block[:n]) == target[len(self.buf):len(self.buf)+n]
        self.buf.extend(block[:n])
        if action: raise fault
        return n
    def flush(self):
        assert stages[0] == (self.tag, bytes(self.buf))
        if faults.get((self.tag, 'flush')): raise fault
        stages.pop(0)

r = random.Random(38)
d, i = Stream('d'), Stream('i')
c = Capture(d, i)
stages, batch, last = [], [], {}
data = index = b''
issued = 0

def enqueue(rows):
    global issued
    for k, b in rows:
        tmp = bytearray(b)
        assert c.add(k, tmp) == issued
        tmp[:] = b'changed'
        batch.append((k, b))
        issued += 1

def seal():
    global data, index
    offsets = {}
    for j in sorted(range(len(batch)), key=lambda j: [k for k,b in batch].index(batch[j][0])):
        k, b = batch[j]
        offsets[j] = len(data)
        for x in b:
            data += bytes([(x-last.get(k,0)) % 256])
            last[k] = x
    for j,(k,b) in enumerate(batch):
        index += struct.pack('<BQII', k, offsets[j], len(b), zlib.crc32(b))
    stages.extend([('d', data), ('i', index)])
    batch.clear()

def attempt(count, key=None, mode=None):
    global faults, fault
    faults, fault = {key: mode}, OSError(key)
    try: assert c.drain() is None and key is None
    except OSError as e:
        assert key is not None
        if mode in ('zero','none'): assert isinstance(e, BlockingIOError)
        else: assert e is fault
    assert c.committed() == count
    if key is None: assert not stages

attempt(0)
enqueue([(255,b''),(0,b'ab'),(255,b'\xff\0'),(0,b'a')])
seal()
attempt(0, ('d',0), 'none')
enqueue([(0,b''),(7,b'A')])
attempt(0, ('d',0), 'after')
attempt(0, ('d',1), 'zero')
attempt(0, ('d',len(data)-1), 'after')
attempt(0, ('d','flush'), True)
enqueue([(0,b'\x06'), (7,b'BC')])
attempt(0, ('i',0), 'before')
attempt(0, ('i',0), 'after')
attempt(0, ('i','flush'), True)
enqueue([(255,b'x')])
seal()
attempt(4, ('d',len(d.buf)), 'after')
for turn in range(30):
    before = issued
    enqueue([(r.choice([0,7,255,1]), r.randbytes(0 if not turn else r.randrange(9))) for _ in range(9)])
    seal()
    attempt(before, ('i',len(index)-153), 'after')
    attempt(before, ('i','flush'), True)
attempt(issued)
attempt(issued)
assert (d.buf,i.buf) == (data,index)
open("_passed", "w").close()
