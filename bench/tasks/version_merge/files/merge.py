class Diff:
    def __init__(self, readers, before, after):
        self.readers, self.times = readers, (before,after)
    def drain(self, send):
        old,new = {},{}
        for read in self.readers:
            while row := read():
                key,rev,end,val = row
                for t,d in zip(self.times,(old,new)):
                    if rev <= t: d[key] = val
        for k in sorted(old.keys()|new.keys()):
            if old.get(k) != new.get(k): send(k,old.get(k),new.get(k))

if __name__ == '__main__':
    out = []
    run = iter([(b'',2,None,b'x'),(b'',1,None,b'y'),None])
    Diff([run.__next__],1,2).drain(lambda *x: out.append(x))
    assert out == [(b'',b'y',b'x')]
