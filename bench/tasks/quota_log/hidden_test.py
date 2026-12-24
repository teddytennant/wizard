from quota import Log
from io import BytesIO
from os.path import commonprefix
from zlib import crc32

def u(n): return n.to_bytes(4,'little')
def add(raw, tx, ops=(), tail=b''):
    body, prev = u(tx), b''
    for k,n in ops:
        p = len(commonprefix([k,prev]))
        body += bytes((p,len(k)-p))+k[p:]+n.to_bytes(8,'little',signed=True)
        prev = k
    body += tail
    return raw+u(len(body))+body+u(crc32(body,int.from_bytes(raw[-4:],'little')))

class Disk(BytesIO):
    fault = log = None
    calls = 0
    def read(self,n=-1):
        assert self.log is None
        return super().read(3 if n<0 else min(n,3))
    def write(self,b):
        self.check()
        if self.fault == 0: return 0
        n = super().write(b[:5])
        if self.fault == self.calls: raise boom
        return n
    def flush(self):
        self.check()
        if self.fault == 'flush': self.fault = None; raise boom
    def check(self):
        if self.log is None: return
        self.calls += 1
        assert self.log.view() == before

a,b,m = b'x'*255,b'x'*254+b'\0',2**63-1
one,two = [(a,m),(a,-3),(b,7)], [(b,-7),(a,3)]
x = add(add(b'',0,one),2**32-1)
y = add(x,1,two); z = add(y,2,[(a,-m)])
for bad in [y[:i] for i in range(len(x),len(y))] + [
    y[:-1]+bytes([y[-1]^1])+z, x+u(0xffffffff), add(x,0,one),add(x,2**32-1),
    add(x,1,[(a,4),(a,-4)]),add(x,1,[(b,-8),(b,8)]),add(x,1,[(b,-2)],b'!'),
    add(x,1,[(b,0)],bytes([0,255])+b+bytes(8)), add(x,1,[(b'',1)]),
    add(x,1,[],b'\1\1z'+bytes(8)), x+add(b'',1,two)]:
    boom,f = RuntimeError(),Disk(bad); f.seek(2)
    f.log = q = Log(f); before = {a:m-3,b:7}
    def state(data):
        q.view().clear()
        assert (q.view(),f.getvalue(),f.tell()) == (before,data,len(data))
    state(x)
    assert q.post(0,iter(one)) is False and q.post(2**32-1,[]) is False
    for tx,ops in [(0,one[::-1]),(1,[(a,4),(a,-4)]),(1,[(b,-8),(b,8)])]:
        try: q.post(tx,iter(ops))
        except ValueError: pass
        else: assert False
    def broken():
        yield b,2
        raise boom
    try: q.post(1,broken())
    except RuntimeError as e: assert e is boom
    else: assert False
    assert not f.calls
    for fault in [0,1,3,'flush',None]:
        f.fault,f.calls = fault,0
        try: assert q.post(1,iter(two if fault!=3 else [(b,1)])) is True
        except OSError: assert fault == 0
        except RuntimeError as e: assert e is boom and fault
        else: assert fault is None; break
        state(x)
    before = {a:m}; state(y)
    assert q.post(2,[(a,-m)]) is True
    before = {}; state(z)
    assert Log(Disk(z)).post(1,two) is False
f = BytesIO(); q = Log(f); raw = bytearray()
for i in range(40000):
    ops = [(u(i),i),(u(i)+b'x',0)] if i else []
    assert q.post(i,iter(ops)) is True
    raw.extend(add(bytes(raw[-4:]),i,ops)[4 if i else 0:])
assert f.getvalue()==raw
assert q.view()==Log(f).view()=={u(i):i for i in range(1,40000)}
open("_passed", "w").close()
