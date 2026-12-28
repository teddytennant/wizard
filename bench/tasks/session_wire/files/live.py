from sessions import batch

class Live:
    def __init__(self,gap):
        self.gap,self.events = gap,[]
    def push(self,event): self.events.append(event)
    def at(self,i):
        t = next(e[2] for e in self.events if e[0]==i)
        return next(x for x in batch(self.gap,self.events) if x[0]<=t<=x[1])
    def flush(self,emit):
        for row in batch(self.gap,self.events): emit(row[0],row)

if __name__ == '__main__':
    l = Live(2)
    l.push((1,1,2,-5)); l.push((2,1,4,8))
    assert l.at(1) == (2,4,2,3,3)
