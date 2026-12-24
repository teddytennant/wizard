from pump import Pump
from random import Random
r = Random(637)

def exercise(cls,n,patches,b,s,stop):
    log,errors = [],{}
    class Handle:
        def __init__(self,k):
            self.id = len(log),k
            call('open',k)
        def read(self,o,m):
            if call('read',self.id,o,m): return b''
            return bytes((o+i+ord(self.id[1] or "!"))%256 for i in range(min(m,3)))
        def close(self): call('close',self.id)
    def call(*args):
        i = len(log); log.append(args)
        if i%13 in (6,7) or (turn>=stop and args[0]=='close'): raise errors.setdefault(i,RuntimeError(i))
        return i%11==5
    turn = -1
    p = cls(n,iter(patches),b,s,Handle)
    for turn in range(stop+2):
        def send(pos,data,t=turn):
            assert type(data) is bytes
            call('send',pos,data,t)
        try:
            if turn==stop: p.close(); log.append('abort')
            else: log.append(('step',p.step(send)))
        except RuntimeError as e:
            assert errors[e.args[0]] is e; log.append(('error',e.args))
        except EOFError: log.append('empty')
    return log

class Oracle:
    def __init__(self,n,patches,b,s,op):
        self.s,self.op,self.handles,self.buf = s,op,{},b''
        cells = [(None,0)]*n
        for a,z,k,o in patches:
            for i in range(a,z): cells[i] = (k,o+i-a)
        self.todo = []
        for i,(k,o) in enumerate(cells):
            if not i%b or cells[i-1][0]!=k or (k is not None and cells[i-1][1]+1!=o):
                self.todo.append([i,k,o,0])
            self.todo[-1][3]+=1
    def step(self,send):
        if not self.todo: self.close(); return False
        p,k,o,m = self.todo[0]; h = self.handles
        if k is None: self.buf = bytes(m)
        else:
            if k not in h:
                if len(h)==self.s: h.pop(next(iter(h))).close()
                h[k] = self.op(k)
            h[k] = h.pop(k)
            while len(self.buf)<m:
                x = h[k].read(o+len(self.buf),m-len(self.buf))
                if not x: raise EOFError
                self.buf += x
        send(p,self.buf); self.buf = b''; self.todo.pop(0)
        return True
    def close(self):
        self.todo.clear(); first = None
        while self.handles:
            try: self.handles.popitem()[1].close()
            except RuntimeError as e: first = first or e
        if first: raise first

for t in range(22):
    args = 66,[(0,36,'',0),(4,25,'',4),(10,14,'x',3),(35,48,'y',0),(48,58,'',7),(58,66,'z',0)],17,3,t
    assert exercise(Pump,*args)==exercise(Oracle,*args)
for j in range(240):
    n = r.randrange(100)
    patches = [(*sorted(r.choices(range(n+1),k=2)),r.choice([None,*'abcde']),r.randrange(15)) for _ in range(j%36)]
    args = n,patches,r.randrange(1,20),1+j%4,200 if j%3 else j%18
    assert exercise(Pump,*args)==exercise(Oracle,*args)
class Source:
    def read(self,o,n): return b'x'*n
    def close(self): pass
p = Pump(2**60,((i,2**60,None if i%2 else 'X',i) for i in range(60000)),97,1,lambda k: Source())
out = []
for i in range(60000):
    assert p.step(lambda a,b:out.append((a,b))) is True
    assert out[-1]==(i,b'x' if not i%2 else bytes(1 if i<59999 else 97-i%97))
p.close()
open("_passed", "w").close()
