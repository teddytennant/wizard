from trace import pack, unpack
from random import Random


def encode(xs, force=None):
    out = len(xs).to_bytes(4,'little')
    arr = [0,0] + xs
    codes = []
    for a,b,c in zip(arr,arr[1:],xs):
        x = (c-2*b+a+2**63)%2**64-2**63
        codes.append(2*abs(x)-(x<0))
    for i in range(0,len(xs),32):
        opts = []
        for w in range(65):
            m = 2**w-1
            low = 0
            rest = []
            for j,x in enumerate(codes[i:i+32]):
                low |= (x&m) << (j*w)
                if x&m == m:
                    x >>= w
                    while x > 127:
                        rest.append(128+x%128)
                        x //= 128
                    rest.append(x)
                elif x > m:
                    break
            else:
                opts.append(bytes([w])+low.to_bytes(((j+1)*w+7)//8,'little')+bytes(rest))
        out += min(opts,key=len) if force is None else opts[force]
    return out


def reject(buf):
    try:
        unpack(buf)
    except ValueError:
        return
    raise AssertionError(buf[:50])


r = Random(217)
edge = [0,1,-1,-64,64,2**63-1,-2**63]
for xs in [[],edge*18,list(range(99)),[0]*31+[-2**63],[-1]*33] + [
    [r.choice(edge) if i%4 else r.randrange(-2**63,2**63) for _ in range(i)]
    for i in range(1,131)]:
    buf = encode(xs)
    assert pack(iter(xs)) == buf and unpack(buf) == xs
    for other in (encode(xs,0),encode(xs,-1),buf+b'\0',buf[:-1]):
        if other != buf:
            reject(other)
    for _ in range(4):
        k = r.randrange(len(buf))
        bad = buf[:k]+bytes([buf[k] ^ (1<<r.randrange(8))])+buf[k+1:]
        try:
            got = unpack(bad)
        except ValueError:
            continue
        assert encode(got) == bad

for w in range(1,64):
    # Last residual hits a narrow escape, other fields stay below it.
    xs = [0]*30+[2**(w-1)-1,2**w-2-3*2**(w-1)]
    buf = encode(xs)
    assert pack(xs) == buf and unpack(buf) == xs
    if w == 5:
        for i in range(len(buf)):
            reject(buf[:i])
for tail in [b'',b'\0',b'\0\x80\0', b'\0'+b'\x80'*9+b'\x02',
             b'\x41'+bytes(9),b'\xff', b'\0'+b'\x81'*50000+b'\0']:
    reject(b'\1\0\0\0'+tail)
reject(b'\xff'*4)
buf = encode([0]*7)
assert buf[4] == 1
reject(buf[:-1]+b'\x80')
xs = [r.randrange(-2**63,2**63) if i%64 < 32 else i for i in range(100000)]
assert unpack(pack(iter(xs))) == xs
open("_passed", "w").close()
