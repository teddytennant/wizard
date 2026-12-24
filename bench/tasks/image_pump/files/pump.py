from layout import packets

class Pump:
    def __init__(self,size,patches,block,slots,acquire):
        self.parts = packets(size,patches,block)
        self.acquire,self.cache,self.slots = acquire,{},slots
    def step(self,send):
        part = next(self.parts,None)
        if not part: self.close(); return False
        p,k,o,n = part
        if k not in self.cache:
            if len(self.cache)==self.slots: self.cache.popitem()[1].close()
            self.cache[k] = self.acquire(k)
        send(p,self.cache[k].read(o,n))
        return True
    def close(self):
        for h in self.cache.values(): h.close()

if __name__=='__main__':
    p,out = Pump(8,[],4,1,lambda k:None),[]
    assert p.step(lambda pos,data:out.append((pos,data))) and out==[(0,bytes(4))]
